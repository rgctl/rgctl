//! SCC-based blast radius engine using dense bitsets.
//!
//! This module provides a high-performance blast radius analyzer that:
//! 1. Condenses the graph into SCCs (Strongly Connected Components)
//! 2. Builds a DAG from the condensed graph
//! 3. Precomputes reachability using topological propagation
//! 4. Provides O(1) blast radius lookups
//!
//! Performance characteristics:
//! - Build time: O(V + E) for SCC + O(V² / 64) for bitset propagation
//! - Query time: O(1) bitset read
//! - Memory: O(V² / 64) for dense bitsets (~3.4 GB for 150K nodes)

use bit_set::BitSet;
use petgraph::algo::toposort;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use rgctl_error::{Error, Result};
use rgctl_graph::backend::{GraphBackend, MemoryBackend};
use rgctl_graph::schema::NodeType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

use crate::blast_engine_snapshot::{FLAT_SCC_COMPRESSION_THRESHOLD, ReachabilityStore};
use crate::centrality::CentralityScores;
use crate::policy::{PolicyRegistry, evaluate_policies};

/// A strongly connected component in the condensed graph.
#[derive(Debug, Clone)]
pub struct SccNode {
    /// SCC identifier (index in the DAG)
    pub id: usize,
    /// Member node UUIDs in this SCC
    pub members: Vec<Uuid>,
    /// Representative node name (for display)
    pub name: String,
}

/// Blast radius analysis engine using SCC condensation + dense bitsets.
pub struct BlastRadiusEngine {
    /// SCC-condensed DAG
    dag: DiGraph<SccNode, ()>,
    /// Original node UUID → SCC index mapping
    node_to_scc: HashMap<Uuid, NodeIndex>,
    /// SCC index → original node UUIDs mapping
    scc_members: Vec<Vec<Uuid>>,
    /// Dense node index (`0..total_members` in `scc_members` flatten order) → UUID.
    dense_to_uuid: Vec<Uuid>,
    /// Node UUID → dense node index for O(1) incoming CSR lookup.
    node_to_dense: rustc_hash::FxHashMap<Uuid, u32>,
    /// Compact CSR offsets (`len = dense_to_uuid.len() + 1`) for direct incoming `Calls`.
    incoming_offsets: Vec<u32>,
    /// Compact CSR caller dense node indices (4 B/edge vs 32 B/edge UUID pairs).
    incoming_callers: Vec<u32>,
    /// Precomputed reachability (eager at build time; lazy after snapshot load).
    reachability: ReachabilityStore,
    /// Total number of SCCs
    scc_count: usize,
}

impl BlastRadiusEngine {
    /// Build on the upstream `Calls` closure of `seed_ids` (PR-scoped subgraph).
    pub fn build_scoped(store: &rgctl_graph::SnapshotNodeStore, seed_ids: &[Uuid]) -> Result<Self> {
        use crate::scoped_policy::{collect_upstream_call_closure, hydrate_subset_hot};
        use std::collections::HashSet;

        let seeds: HashSet<Uuid> = seed_ids.iter().copied().collect();
        if seeds.is_empty() {
            return Self::build(&MemoryBackend::new());
        }
        let ids = collect_upstream_call_closure(store, &seeds)?;
        // Hot-column stubs only — zero cold NodeExtension deserializations.
        let backend = hydrate_subset_hot(store, &ids)?;
        Self::build(&backend)
    }

    /// Build the engine from a memory backend.
    ///
    /// This performs:
    /// 1. SCC decomposition (Kosaraju's algorithm)
    /// 2. DAG condensation
    /// 3. Topological sort
    /// 4. Reachability propagation in reverse topo order
    pub fn build(backend: &MemoryBackend) -> Result<Self> {
        use crate::graph_utils::PetGraphView;

        let view = PetGraphView::from_backend(backend)?;
        Self::build_from_view(backend, &view)
    }

    /// Build the engine from an existing topology view (avoids rebuilding petgraph).
    pub fn build_from_view(
        backend: &MemoryBackend,
        view: &crate::graph_utils::PetGraphView,
    ) -> Result<Self> {
        Self::build_from_view_lookup(backend, view)
    }

    /// Build from topology + any [`crate::node_lookup::NodeLookup`] (cold mmap or live backend).
    pub fn build_from_view_lookup<L: crate::node_lookup::NodeLookup + ?Sized>(
        lookup: &L,
        view: &crate::graph_utils::PetGraphView,
    ) -> Result<Self> {
        use rgctl_graph::schema::EdgeType;

        let node_count = view.node_count();

        // Step 1: SCC on Calls-filtered CSR (no DiGraph materialization).
        let sccs = view.topo.kosaraju_scc_filtered(&[EdgeType::Calls]);
        let scc_count = sccs.len();

        tracing::info!(
            scc_count,
            original_nodes = node_count,
            reduction_percent =
                ((node_count - scc_count) as f64 / node_count.max(1) as f64 * 100.0),
            "SCC decomposition complete"
        );

        // Step 2: Dense node → SCC mapping (index == NodeIndex).
        let mut node_to_scc_idx = vec![usize::MAX; node_count];
        let mut node_to_dense_idx = vec![u32::MAX; node_count];
        let mut scc_members: Vec<Vec<Uuid>> = vec![Vec::new(); scc_count];
        let mut dense_to_uuid: Vec<Uuid> = Vec::with_capacity(node_count);

        for (scc_id, component) in sccs.iter().enumerate() {
            for &node_u32 in component {
                let node_idx = NodeIndex::new(node_u32 as usize);
                node_to_scc_idx[node_u32 as usize] = scc_id;
                if let Some(uuid) = view.get_uuid(node_idx) {
                    let dense_id = dense_to_uuid.len() as u32;
                    node_to_dense_idx[node_u32 as usize] = dense_id;
                    dense_to_uuid.push(uuid);
                    scc_members[scc_id].push(uuid);
                }
            }
        }

        // Step 3: Build UUID → SCC and UUID → dense mappings
        let mut node_to_scc: HashMap<Uuid, NodeIndex> = HashMap::with_capacity(dense_to_uuid.len());
        let mut node_to_dense: rustc_hash::FxHashMap<Uuid, u32> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(
                dense_to_uuid.len(),
                Default::default(),
            );
        let mut next_dense = 0u32;
        for (scc_id, members) in scc_members.iter().enumerate() {
            for &uuid in members {
                node_to_scc.insert(uuid, NodeIndex::new(scc_id));
                node_to_dense.insert(uuid, next_dense);
                next_dense += 1;
            }
        }

        // Step 4: Build condensed DAG
        let mut dag: DiGraph<SccNode, ()> = DiGraph::new();
        let mut scc_node_indices: Vec<NodeIndex> = Vec::with_capacity(scc_count);

        for (scc_id, members) in scc_members.iter().enumerate() {
            // Choose representative name
            let name = if !members.is_empty() {
                members
                    .iter()
                    .find_map(|uuid| {
                        lookup
                            .get_node(*uuid)
                            .ok()
                            .flatten()
                            .filter(|n| n.node_type == NodeType::Function)
                            .map(|n| n.name.to_string())
                    })
                    .unwrap_or_else(|| {
                        lookup
                            .get_node(members[0])
                            .ok()
                            .flatten()
                            .map(|n| n.name.to_string())
                            .unwrap_or_else(|| format!("SCC_{}", scc_id))
                    })
            } else {
                format!("SCC_{}", scc_id)
            };

            let scc_node = SccNode {
                id: scc_id,
                members: members.clone(),
                name,
            };

            let idx = dag.add_node(scc_node);
            scc_node_indices.push(idx);
        }

        // Step 5: Add call edges between SCCs and collect compact (to_dense, from_dense) pairs
        let mut added_edges: rustc_hash::FxHashSet<(usize, usize)> = Default::default();
        let mut incoming_pairs: Vec<(u32, u32)> = Vec::new();
        view.for_each_edge(|src, dst, ty| {
            if ty != EdgeType::Calls {
                return;
            }
            let from_scc = node_to_scc_idx[src.index()];
            let to_scc = node_to_scc_idx[dst.index()];
            if from_scc == usize::MAX || to_scc == usize::MAX {
                return;
            }

            if src != dst {
                let from_d = node_to_dense_idx[src.index()];
                let to_d = node_to_dense_idx[dst.index()];
                if from_d != u32::MAX && to_d != u32::MAX {
                    incoming_pairs.push((to_d, from_d));
                }
            }
            if from_scc != to_scc && added_edges.insert((from_scc, to_scc)) {
                dag.add_edge(scc_node_indices[from_scc], scc_node_indices[to_scc], ());
            }
        })?;
        incoming_pairs.sort_unstable();
        incoming_pairs.dedup();
        let mut incoming_offsets = vec![0u32; dense_to_uuid.len() + 1];
        for &(to_d, _) in &incoming_pairs {
            incoming_offsets[to_d as usize + 1] += 1;
        }
        for i in 1..incoming_offsets.len() {
            incoming_offsets[i] += incoming_offsets[i - 1];
        }
        let incoming_callers: Vec<u32> = incoming_pairs.into_iter().map(|(_, from)| from).collect();

        tracing::info!(
            dag_nodes = dag.node_count(),
            dag_edges = dag.edge_count(),
            "DAG condensation complete"
        );

        // Step 7: Reachability — eager bitsets for condensed graphs; on-demand DAG for flat graphs.
        let scc_fraction = scc_count as f64 / node_count.max(1) as f64;
        let reachability = if scc_fraction >= FLAT_SCC_COMPRESSION_THRESHOLD {
            tracing::info!(
                scc_fraction = %format!("{:.3}", scc_fraction),
                scc_count,
                "Flat call graph — skipping eager reachability propagation (on-demand queries)"
            );
            let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); scc_count];
            for edge in dag.edge_references() {
                incoming[edge.target().index()].push(edge.source().index());
            }
            ReachabilityStore::from_dag_on_demand(incoming, scc_count)
        } else {
            let sorted = toposort(&dag, None).map_err(|_| {
                Error::GraphError("DAG contains cycles after SCC condensation".into())
            })?;

            let mut reachability: Vec<BitSet> = vec![BitSet::new(); scc_count];

            for &scc_idx in sorted.iter() {
                let scc_id: usize = scc_idx.index();
                let mut reach = BitSet::new();

                reach.insert(scc_id);

                for parent_idx in dag.neighbors_directed(scc_idx, petgraph::Direction::Incoming) {
                    let parent_id = parent_idx.index();
                    reach.union_with(&reachability[parent_id]);
                }

                reachability[scc_id] = reach;
            }

            let total_bits: usize = reachability.iter().map(|bs| bs.len()).sum();
            let avg_reachability = total_bits as f64 / scc_count as f64;

            tracing::info!(
                scc_count,
                avg_reachability,
                "Reachability propagation complete"
            );

            ReachabilityStore::from_eager(reachability, scc_count)
        };

        Ok(Self {
            dag,
            node_to_scc,
            scc_members,
            dense_to_uuid,
            node_to_dense,
            incoming_offsets,
            incoming_callers,
            reachability,
            scc_count,
        })
    }

    /// Analyze blast radius by unique symbol name.
    pub fn analyze_by_name(
        &self,
        backend: &MemoryBackend,
        symbol_name: &str,
    ) -> Result<BlastRadiusResult> {
        let (id, _) = crate::blast_radius::resolve_unique_symbol(backend, symbol_name)?;
        self.analyze(id)
    }

    /// Analyze blast radius for a function by UUID.
    ///
    /// Returns the set of all UUIDs that are reachable (upstream callers).
    pub fn analyze(&self, func_id: Uuid) -> Result<BlastRadiusResult> {
        self.analyze_with_policy(func_id, None, None, None)
    }

    /// Analyze blast radius and enforce optional policy guardrails.
    pub fn analyze_with_policy(
        &self,
        func_id: Uuid,
        backend: Option<&MemoryBackend>,
        registry: Option<&PolicyRegistry>,
        centrality: Option<&HashMap<Uuid, CentralityScores>>,
    ) -> Result<BlastRadiusResult> {
        let result = self.analyze_inner(func_id)?;

        if let (Some(backend), Some(registry)) = (backend, registry) {
            evaluate_policies(
                func_id,
                &result.impact_zone_ids,
                registry,
                backend,
                centrality,
            )?;
        }

        Ok(result)
    }

    fn analyze_inner(&self, func_id: Uuid) -> Result<BlastRadiusResult> {
        let scc_idx = self
            .node_to_scc
            .get(&func_id)
            .ok_or_else(|| Error::NodeNotFound(func_id.to_string()))?;

        let scc_id = scc_idx.index();
        let reachable_sccs = self.reachability.row_bitset(scc_id)?;

        // Expand SCCs to individual function node UUIDs (exclude structural nodes)
        let mut impact_zone_ids = Vec::new();
        for scc in reachable_sccs.iter() {
            for &uuid in &self.scc_members[scc] {
                if uuid != func_id {
                    impact_zone_ids.push(uuid);
                }
            }
        }

        let mut direct_caller_ids: Vec<Uuid> = self
            .node_to_dense
            .get(&func_id)
            .and_then(|&dense| {
                let idx = dense as usize;
                let start = *self.incoming_offsets.get(idx)? as usize;
                let end = *self.incoming_offsets.get(idx + 1)? as usize;
                self.incoming_callers.get(start..end)
            })
            .map(|callers| {
                callers
                    .iter()
                    .filter_map(|&caller| self.dense_to_uuid.get(caller as usize).copied())
                    .collect()
            })
            .unwrap_or_default();
        direct_caller_ids.sort_unstable();

        let impact_count = impact_zone_ids.len();
        let direct_count = direct_caller_ids.len();

        let score = calculate_impact_score(direct_count, impact_count);

        Ok(BlastRadiusResult {
            symbol_id: func_id,
            direct_caller_ids,
            impact_zone_ids,
            score,
            scc_id,
            scc_size: self.scc_members[scc_id].len(),
        })
    }

    /// Filter impact zone to function nodes only (for display / policy on call graph).
    pub fn filter_function_impact(
        backend: &MemoryBackend,
        impact_zone_ids: &[Uuid],
    ) -> Result<Vec<Uuid>> {
        Ok(impact_zone_ids
            .iter()
            .copied()
            .filter(|id| {
                backend
                    .get_node(*id)
                    .ok()
                    .flatten()
                    .is_some_and(|n| n.node_type == NodeType::Function)
            })
            .collect())
    }

    /// Get reach centrality (blast radius size) for all functions.
    ///
    /// This is essentially free - just the cardinality of each SCC's reachability bitset.
    pub fn reach_centrality(&self) -> HashMap<Uuid, usize> {
        let mut centrality = HashMap::new();

        for (scc_id, members) in self.scc_members.iter().enumerate() {
            let reach = self
                .reachability
                .row_bitset(scc_id)
                .expect("reachability row in bounds")
                .len();
            for &uuid in members {
                centrality.insert(uuid, reach);
            }
        }

        centrality
    }

    /// Get statistics about the engine.
    pub fn stats(&self) -> EngineStats {
        let memory_bytes = if self.reachability.is_on_demand() || self.reachability.is_lazy() {
            self.scc_count * 64
        } else {
            self.scc_count * self.scc_count / 8
        };
        let avg_scc_size =
            self.scc_members.iter().map(|m| m.len()).sum::<usize>() as f64 / self.scc_count as f64;

        EngineStats {
            scc_count: self.scc_count,
            dag_edges: self.dag.edge_count(),
            avg_scc_size,
            memory_mb: memory_bytes as f64 / (1024.0 * 1024.0),
        }
    }

    /// True when reachability rows are loaded lazily from a v2 engine snapshot.
    pub fn reachability_is_lazy(&self) -> bool {
        self.reachability.is_lazy()
    }

    /// True when reachability is computed on demand from the condensed DAG (flat graphs).
    pub fn uses_on_demand_reachability(&self) -> bool {
        self.reachability.is_on_demand()
    }

    /// Serialize engine state for mmap reload (sparse + zstd-compressed reachability).
    pub fn to_engine_snapshot(
        &self,
        graph_digest: String,
    ) -> crate::blast_engine_snapshot::BlastEngineSnapshot {
        use crate::blast_engine_snapshot::{
            ReachabilityRow, bitset_to_words, compress_words, words_popcount,
        };
        use rayon::prelude::*;

        let reachability_rows: Vec<ReachabilityRow> =
            if let Some(eager) = self.reachability.eager_slice() {
                eager
                    .par_iter()
                    .enumerate()
                    .filter_map(|(idx, bs)| {
                        let words = bitset_to_words(bs, self.scc_count);
                        if words_popcount(&words) <= 1 {
                            return None;
                        }
                        compress_words(&words)
                            .ok()
                            .map(|compressed| ReachabilityRow {
                                scc_idx: idx as u32,
                                compressed,
                            })
                    })
                    .collect()
            } else {
                Vec::new()
            };

        crate::blast_engine_snapshot::BlastEngineSnapshot {
            graph_digest,
            scc_count: self.scc_count,
            dag_edges: self
                .dag
                .edge_indices()
                .map(|e| {
                    let (a, b) = self.dag.edge_endpoints(e).unwrap();
                    (a.index(), b.index())
                })
                .collect(),
            incoming_offsets: self.incoming_offsets.clone(),
            incoming_callers: self.incoming_callers.clone(),
            scc_members: self.scc_members.clone(),
            scc_names: self
                .dag
                .node_weights()
                .map(|n| n.name.to_string())
                .collect(),
            node_to_scc: self
                .node_to_scc
                .iter()
                .map(|(uuid, idx)| (*uuid, idx.index()))
                .collect(),
            reachability_words: Vec::new(),
            reachability_rows,
        }
    }

    /// Serialize directly to `path` without cloning `incoming_callers` or `scc_members`.
    pub fn write_engine_snapshot(&self, graph_digest: &str, path: &std::path::Path) -> Result<()> {
        use crate::blast_engine_snapshot::{
            BlastEngineSnapshotRef, ReachabilityRow, bitset_to_words, compress_words,
            words_popcount,
        };
        use rayon::prelude::*;

        let reachability_rows: Vec<ReachabilityRow> =
            if let Some(eager) = self.reachability.eager_slice() {
                eager
                    .par_iter()
                    .enumerate()
                    .filter_map(|(idx, bs)| {
                        let words = bitset_to_words(bs, self.scc_count);
                        if words_popcount(&words) <= 1 {
                            return None;
                        }
                        let compressed = compress_words(&words).ok()?;
                        Some(ReachabilityRow {
                            scc_idx: idx as u32,
                            compressed,
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let dag_edges: Vec<(usize, usize)> = self
            .dag
            .edge_indices()
            .map(|e| {
                let (a, b) = self.dag.edge_endpoints(e).unwrap();
                (a.index(), b.index())
            })
            .collect();
        let scc_names: Vec<String> = self
            .dag
            .node_weights()
            .map(|n| n.name.to_string())
            .collect();
        let node_to_scc: Vec<(Uuid, usize)> = self
            .node_to_scc
            .iter()
            .map(|(uuid, idx)| (*uuid, idx.index()))
            .collect();
        let snap_ref = BlastEngineSnapshotRef {
            graph_digest,
            scc_count: self.scc_count,
            dag_edges: &dag_edges,
            incoming_offsets: &self.incoming_offsets,
            incoming_callers: &self.incoming_callers,
            scc_members: &self.scc_members,
            scc_names: &scc_names,
            node_to_scc: &node_to_scc,
            reachability_words: &[],
            reachability_rows: &reachability_rows,
        };
        snap_ref.write_to_path(path)
    }

    /// Reconstruct engine without running SCC decomposition.
    pub fn from_engine_snapshot(
        snapshot: crate::blast_engine_snapshot::BlastEngineSnapshot,
    ) -> Result<Self> {
        use crate::blast_engine_snapshot::ReachabilityStore;
        use petgraph::graph::{DiGraph, NodeIndex};

        let mut dag: DiGraph<SccNode, ()> = DiGraph::new();
        for (id, members) in snapshot.scc_members.iter().enumerate() {
            let name = snapshot
                .scc_names
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("SCC_{id}"));
            dag.add_node(SccNode {
                id,
                members: members.clone(),
                name,
            });
        }
        for (from, to) in &snapshot.dag_edges {
            dag.add_edge(NodeIndex::new(*from), NodeIndex::new(*to), ());
        }

        let mut node_to_scc = HashMap::with_capacity(snapshot.node_to_scc.len());
        for (uuid, scc_id) in &snapshot.node_to_scc {
            node_to_scc.insert(*uuid, NodeIndex::new(*scc_id));
        }

        let total_members: usize = snapshot.scc_members.iter().map(Vec::len).sum();
        let mut dense_to_uuid = Vec::with_capacity(total_members);
        let mut node_to_dense: rustc_hash::FxHashMap<Uuid, u32> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(total_members, Default::default());
        for members in &snapshot.scc_members {
            for &uuid in members {
                let dense = dense_to_uuid.len() as u32;
                dense_to_uuid.push(uuid);
                node_to_dense.insert(uuid, dense);
            }
        }

        let reachability = ReachabilityStore::from_snapshot(&snapshot)?;

        Ok(Self {
            dag,
            node_to_scc,
            scc_members: snapshot.scc_members,
            dense_to_uuid,
            node_to_dense,
            incoming_offsets: snapshot.incoming_offsets,
            incoming_callers: snapshot.incoming_callers,
            reachability,
            scc_count: snapshot.scc_count,
        })
    }
}

/// Result of blast radius analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlastRadiusResult {
    /// The analyzed function UUID
    pub symbol_id: Uuid,
    /// Direct callers (immediate predecessors)
    pub direct_caller_ids: Vec<Uuid>,
    /// Full impact zone (transitive callers, excluding self)
    pub impact_zone_ids: Vec<Uuid>,
    /// Impact score (0-100)
    pub score: f64,
    /// SCC ID this function belongs to
    pub scc_id: usize,
    /// Number of functions in the same SCC (cycle size)
    pub scc_size: usize,
}

/// Engine statistics.
#[derive(Debug, Clone)]
pub struct EngineStats {
    /// Number of SCCs
    pub scc_count: usize,
    /// Number of edges in the DAG
    pub dag_edges: usize,
    /// Average SCC size
    pub avg_scc_size: f64,
    /// Memory usage in MB
    pub memory_mb: f64,
}

fn calculate_impact_score(direct_count: usize, impact_count: usize) -> f64 {
    impact_score_from_counts(direct_count, impact_count)
}

/// Impact score (0–100) from direct and transitive caller counts.
pub fn impact_score_from_counts(direct_count: usize, impact_count: usize) -> f64 {
    if direct_count == 0 && impact_count == 0 {
        return 0.0;
    }

    // Direct callers: 0-40 points (capped)
    let direct_component = (direct_count as f64 * 25.0).min(40.0);

    // Transitive impact: 0-60 points (capped)
    let transitive_component = (impact_count as f64 * 0.05).min(60.0);

    (direct_component + transitive_component).min(100.0)
}

#[cfg(test)]
#[path = "tests/blast_radius_scc_tests.rs"]
mod tests;
