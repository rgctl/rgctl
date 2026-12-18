//! In-memory graph backend
//!
//! **Structure:** `HashMap<Uuid, Node>` + `Vec<Edge>` under `RwLock`, with secondary indexes
//! (name, type, label, property, edge-type). **Complexity:** O(1) indexed lookup; O(E) edge scans.

use crate::backend::trait_def::GraphBackend;
use crate::intern::StringInterner;
use crate::normalize_path_str;
use crate::schema::{Edge, EdgeType, Node, NodeType};
use petgraph::graph::{DiGraph, NodeIndex};
use rgctl_error::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use tracing::trace;
use uuid::Uuid;

type PropertyIndex = HashMap<Arc<str>, HashMap<Arc<str>, Vec<Uuid>>>;

fn read_lock<T>(lock: &RwLock<T>) -> Result<std::sync::RwLockReadGuard<'_, T>> {
    lock.read()
        .map_err(|e| Error::GraphError(format!("Lock poisoned: {e}")))
}

fn write_lock<T>(lock: &RwLock<T>) -> Result<std::sync::RwLockWriteGuard<'_, T>> {
    lock.write()
        .map_err(|e| Error::GraphError(format!("Lock poisoned: {e}")))
}

fn expect_read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    read_lock(lock).expect("graph backend lock poisoned")
}

fn expect_write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    write_lock(lock).expect("graph backend lock poisoned")
}

/// In-memory graph backend with secondary indexes for fast queries.
#[derive(Debug, Clone)]
pub struct MemoryBackend {
    nodes: Arc<RwLock<HashMap<Uuid, Node>>>,
    edges: Arc<RwLock<Vec<Edge>>>,
    node_name_index: Arc<RwLock<HashMap<Arc<str>, Vec<Uuid>>>>,
    node_type_index: Arc<RwLock<HashMap<NodeType, Vec<Uuid>>>>,
    node_label_index: Arc<RwLock<HashMap<Arc<str>, Vec<Uuid>>>>,
    node_property_index: Arc<RwLock<PropertyIndex>>,
    edge_type_index: Arc<RwLock<HashMap<EdgeType, Vec<usize>>>>,
    outgoing_adj: Arc<RwLock<HashMap<Uuid, Vec<usize>>>>,
    incoming_adj: Arc<RwLock<HashMap<Uuid, Vec<usize>>>>,
    string_interner: Arc<StringInterner>, // CRITICAL: Must be Arc-wrapped to share pool across clones
    query_cache: Arc<RwLock<HashMap<String, Vec<Node>>>>,
}

impl MemoryBackend {
    /// Create a new in-memory backend
    pub fn new() -> Self {
        Self {
            nodes: Arc::new(RwLock::new(HashMap::new())),
            edges: Arc::new(RwLock::new(Vec::new())),
            node_name_index: Arc::new(RwLock::new(HashMap::new())),
            node_type_index: Arc::new(RwLock::new(HashMap::new())),
            node_label_index: Arc::new(RwLock::new(HashMap::new())),
            node_property_index: Arc::new(RwLock::new(HashMap::new())),
            edge_type_index: Arc::new(RwLock::new(HashMap::new())),
            outgoing_adj: Arc::new(RwLock::new(HashMap::new())),
            incoming_adj: Arc::new(RwLock::new(HashMap::new())),
            string_interner: Arc::new(StringInterner::new()), // Wrap in Arc
            query_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Hydrate a backend from a prepared mmap snapshot (fast binary path).
    pub fn from_prepared_snapshot(
        prepared: &crate::snapshot::PreparedGraphSnapshot,
    ) -> Result<Self> {
        Self::hydrate_prepared(prepared)
    }

    fn hydrate_prepared(prepared: &crate::snapshot::PreparedGraphSnapshot) -> Result<Self> {
        let mut backend = Self::new();
        if prepared.nodes.is_empty() {
            return Ok(backend);
        }

        let mut store = write_lock(&backend.nodes)?;
        let mut name_index = write_lock(&backend.node_name_index)?;
        let mut type_index = write_lock(&backend.node_type_index)?;
        let mut label_index = write_lock(&backend.node_label_index)?;
        let mut property_index = write_lock(&backend.node_property_index)?;

        store.reserve(prepared.nodes.len());
        name_index.reserve(prepared.indexes.name_index.len());
        type_index.reserve(prepared.indexes.type_index.len());

        backend
            .string_interner
            .with_write_pool(prepared.indexes.name_index.len(), |pool| {
                let intern_shared_in_pool =
                    |pool: &mut HashSet<Arc<str>>, value: &mut crate::schema::SharedStr| {
                        if let Some(existing) = pool.get(value.as_str()) {
                            *value = crate::schema::SharedStr::from(Arc::clone(existing));
                        } else {
                            pool.insert(Arc::clone(value.as_arc()));
                        }
                    };
                let intern_str_in_pool = |pool: &mut HashSet<Arc<str>>, value: &str| -> Arc<str> {
                    if let Some(existing) = pool.get(value) {
                        Arc::clone(existing)
                    } else {
                        let arc: Arc<str> = Arc::from(value);
                        pool.insert(Arc::clone(&arc));
                        arc
                    }
                };

                for mut node in prepared.nodes.iter().cloned() {
                    intern_shared_in_pool(pool, &mut node.name);
                    if let Some(qn) = &mut node.qualified_name {
                        intern_shared_in_pool(pool, qn);
                    }
                    if let Some(sig) = &mut node.signature {
                        intern_shared_in_pool(pool, sig);
                    }
                    if let Some(rt) = &mut node.return_type {
                        intern_shared_in_pool(pool, rt);
                    }
                    if let Some(hash) = &mut node.code_hash {
                        intern_shared_in_pool(pool, hash);
                    }
                    if let Some(fp) = &mut node.file_path {
                        intern_shared_in_pool(pool, fp);
                    }
                    if !node.labels.is_empty() {
                        for label in &mut node.labels {
                            let arc = intern_str_in_pool(pool, label);
                            *label = arc.to_string();
                            label_index.entry(arc).or_default().push(node.id);
                        }
                    }
                    if !node.properties.is_empty() {
                        let props: Vec<(String, String)> = node.properties.drain().collect();
                        for (k, v) in props {
                            let k_arc = intern_str_in_pool(pool, &k);
                            let v_arc = intern_str_in_pool(pool, &v);
                            node.properties.insert(k_arc.to_string(), v_arc.to_string());
                            property_index
                                .entry(k_arc)
                                .or_default()
                                .entry(v_arc)
                                .or_default()
                                .push(node.id);
                        }
                    }
                    store.insert(node.id, node);
                }

                for (name, ids) in &prepared.indexes.name_index {
                    let name_arc = intern_str_in_pool(pool, name);
                    name_index.insert(name_arc, ids.clone());
                }
            })?;

        for (node_type, ids) in &prepared.indexes.type_index {
            type_index.insert(*node_type, ids.clone());
        }

        drop(property_index);
        drop(label_index);
        drop(type_index);
        drop(name_index);
        drop(store);

        backend.insert_edges_batch(prepared.edges.clone())?;
        Ok(backend)
    }

    /// Get all nodes
    pub fn all_nodes(&self) -> Result<Vec<Node>> {
        let nodes = read_lock(&self.nodes)?;
        Ok(nodes.values().cloned().collect())
    }

    /// Get all edges
    pub fn all_edges(&self) -> Result<Vec<Edge>> {
        let edges = read_lock(&self.edges)?;
        Ok(edges.clone())
    }

    /// Get all node UUIDs in deterministic sorted order (zero-copy except for the Vec of UUIDs)
    pub fn all_node_ids(&self) -> Result<Vec<Uuid>> {
        let nodes = read_lock(&self.nodes)?;
        let mut ids: Vec<Uuid> = nodes.keys().copied().collect();
        ids.sort_unstable();
        Ok(ids)
    }

    /// Get edge topology as (from, to) pairs (zero-copy except for the Vec of tuples)
    pub fn edge_topology(&self) -> Result<Vec<(Uuid, Uuid)>> {
        let edges = read_lock(&self.edges)?;
        Ok(edges.iter().map(|e| (e.from, e.to)).collect())
    }

    /// Get edge topology preserving edge types for typed graph projections.
    pub fn edge_topology_typed(&self) -> Result<Vec<(Uuid, Uuid, EdgeType)>> {
        let edges = read_lock(&self.edges)?;
        Ok(edges.iter().map(|e| (e.from, e.to, e.edge_type)).collect())
    }

    // ========== ZERO-CLONE API (use these for performance) ==========

    /// Zero-allocation node iteration. Passes read-only references to a closure.
    /// Use this instead of all_nodes() to avoid cloning 187K nodes.
    pub fn for_each_node<F>(&self, mut f: F) -> Result<()>
    where
        F: FnMut(&Node),
    {
        let nodes = read_lock(&self.nodes)?;
        for node in nodes.values() {
            f(node);
        }
        Ok(())
    }

    /// Zero-allocation edge iteration.
    pub fn for_each_edge<F>(&self, mut f: F) -> Result<()>
    where
        F: FnMut(&Edge),
    {
        let edges = read_lock(&self.edges)?;
        for edge in edges.iter() {
            f(edge);
        }
        Ok(())
    }

    /// Scoped read-only access to a single node. Returns result of closure.
    pub fn with_node<F, R>(&self, id: Uuid, f: F) -> Result<Option<R>>
    where
        F: FnOnce(&Node) -> R,
    {
        let nodes = read_lock(&self.nodes)?;
        Ok(nodes.get(&id).map(f))
    }

    /// Find node IDs by name (returns UUIDs, not cloned nodes).
    pub fn find_node_ids_by_name(&self, name: &str) -> Result<Vec<Uuid>> {
        let index = read_lock(&self.node_name_index)?;
        Ok(index.get(name).cloned().unwrap_or_default())
    }

    /// Collect nodes for a set of IDs (single nodes-map lock).
    pub fn get_nodes_by_ids(&self, ids: &HashSet<Uuid>) -> Result<Vec<Node>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Find node IDs by label (returns UUIDs, not cloned nodes).
    pub fn find_node_ids_by_label(&self, label: &str) -> Result<Vec<Uuid>> {
        let index = read_lock(&self.node_label_index)?;
        Ok(index.get(label).cloned().unwrap_or_default())
    }

    /// Find node IDs by property key/value (returns UUIDs, not cloned nodes).
    pub fn find_node_ids_by_property(&self, key: &str, value: &str) -> Result<Vec<Uuid>> {
        let index = read_lock(&self.node_property_index)?;
        Ok(index
            .get(key)
            .and_then(|values| values.get(value))
            .cloned()
            .unwrap_or_default())
    }

    /// Find node IDs by type (returns UUIDs, not cloned nodes).
    pub fn find_node_ids_by_type(&self, node_type: NodeType) -> Result<Vec<Uuid>> {
        let index = read_lock(&self.node_type_index)?;
        Ok(index.get(&node_type).cloned().unwrap_or_default())
    }

    /// Collect nodes by type (optimized: uses index + targeted clones, not full scan).
    pub fn collect_nodes_by_type(&self, node_type: NodeType) -> Result<Vec<Node>> {
        let node_ids = self.find_node_ids_by_type(node_type)?;
        let nodes_map = read_lock(&self.nodes)?;
        Ok(node_ids
            .iter()
            .filter_map(|id| nodes_map.get(id).cloned())
            .collect())
    }

    /// Invoke `f` for nodes in sorted UUID order without cloning nodes.
    pub fn for_each_node_by_ids<F>(&self, ids: &[Uuid], mut f: F) -> Result<()>
    where
        F: FnMut(&Node) -> Result<()>,
    {
        let nodes = read_lock(&self.nodes)?;
        for id in ids {
            let node = nodes
                .get(id)
                .ok_or_else(|| Error::NodeNotFound(id.to_string()))?;
            f(node)?;
        }
        Ok(())
    }

    /// Get outgoing edge target IDs (returns UUIDs, not cloned edges).
    pub fn get_outgoing_edge_targets(&self, node_id: Uuid) -> Result<Vec<Uuid>> {
        let edges = read_lock(&self.edges)?;
        let adj = read_lock(&self.outgoing_adj)?;
        Ok(adj
            .get(&node_id)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| edges.get(i).map(|e| e.to))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Get incoming edge source IDs (returns UUIDs, not cloned edges).
    pub fn get_incoming_edge_sources(&self, node_id: Uuid) -> Result<Vec<Uuid>> {
        let edges = read_lock(&self.edges)?;
        let adj = read_lock(&self.incoming_adj)?;
        Ok(adj
            .get(&node_id)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| edges.get(i).map(|e| e.from))
                    .collect()
            })
            .unwrap_or_default())
    }

    // ========== LEGACY API (clones nodes - avoid in hot paths) ==========

    /// Find nodes by name (indexed)
    pub fn find_nodes_by_name(&self, name: &str) -> Result<Vec<Node>> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_name_index)?;
            index.get(name).cloned().unwrap_or_default()
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Find nodes by type (indexed)
    pub fn find_nodes_by_type(&self, node_type: NodeType) -> Result<Vec<Node>> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_type_index)?;
            index.get(&node_type).cloned().unwrap_or_default()
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Find nodes by label (indexed)
    pub fn find_nodes_by_label(&self, label: &str) -> Result<Vec<Node>> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_label_index)?;
            index.get(label).cloned().unwrap_or_default()
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Find nodes by property key/value (indexed).
    pub fn find_nodes_by_property(&self, key: &str, value: &str) -> Result<Vec<Node>> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_property_index)?;
            index
                .get(key)
                .and_then(|values| values.get(value))
                .cloned()
                .unwrap_or_default()
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Find nodes whose names end with the given suffix (uses name index).
    pub fn find_nodes_by_name_suffix(&self, suffix: &str) -> Result<Vec<Node>> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_name_index)?;
            let mut matched = Vec::new();
            for (name, bucket) in index.iter() {
                if name.ends_with(suffix) {
                    matched.extend(bucket.iter().copied());
                }
            }
            matched
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let nodes = read_lock(&self.nodes)?;
        Ok(ids.iter().filter_map(|id| nodes.get(id).cloned()).collect())
    }

    /// Insert multiple nodes with a single nodes-map lock (canonical lock order:
    /// `nodes` -> secondary indexes; last-write-wins dedup with stale index cleanup).
    pub fn insert_nodes_batch(&mut self, nodes: Vec<Node>) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }

        let start = std::time::Instant::now();
        let node_count = nodes.len();

        trace!(node_count, "insert_nodes_batch starting");

        let intern_start = std::time::Instant::now();
        // Deduplicate within the batch (last-write-wins) so each Uuid is indexed once.
        let mut prepared: Vec<Node> = Vec::with_capacity(nodes.len());
        let mut pos_by_id: rustc_hash::FxHashMap<Uuid, usize> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
        for mut node in nodes {
            self.intern_node(&mut node);
            if let Some(&slot) = pos_by_id.get(&node.id) {
                prepared[slot] = node;
            } else {
                let slot = prepared.len();
                pos_by_id.insert(node.id, slot);
                prepared.push(node);
            }
        }
        trace!(elapsed = ?intern_start.elapsed(), "insert_nodes_batch: string interning complete");

        let store_start = std::time::Instant::now();
        {
            let mut store = write_lock(&self.nodes)?;
            let mut replaced: Vec<Node> = Vec::new();
            for node in &prepared {
                if let Some(prev) = store.remove(&node.id) {
                    replaced.push(prev);
                }
            }
            for old in &replaced {
                self.unindex_node(old)?;
            }
            self.index_nodes(&prepared)?;
            for node in prepared {
                store.insert(node.id, node);
            }
        }
        trace!(elapsed = ?store_start.elapsed(), "insert_nodes_batch: storing and indexing complete");

        self.invalidate_cache()?;
        trace!(elapsed = ?start.elapsed(), "insert_nodes_batch complete");
        Ok(())
    }

    /// Insert multiple edges with a single edges-map lock.
    pub fn insert_edges_batch(&mut self, edges: Vec<Edge>) -> Result<()> {
        if edges.is_empty() {
            return Ok(());
        }

        let start = std::time::Instant::now();
        let edge_count = edges.len();
        trace!(edge_count, "insert_edges_batch starting");

        let mut store = write_lock(&self.edges)?;
        let mut type_index = write_lock(&self.edge_type_index)?;
        let mut outgoing = write_lock(&self.outgoing_adj)?;
        let mut incoming = write_lock(&self.incoming_adj)?;
        for edge in edges {
            let idx = store.len();
            type_index.entry(edge.edge_type).or_default().push(idx);
            outgoing.entry(edge.from).or_default().push(idx);
            incoming.entry(edge.to).or_default().push(idx);
            store.push(edge);
        }
        drop(incoming);
        drop(outgoing);
        drop(type_index);
        drop(store);
        self.invalidate_cache()?;

        trace!(elapsed = ?start.elapsed(), "insert_edges_batch complete");
        Ok(())
    }

    /// Batch update node properties with minimal lock contention.
    ///
    /// This method updates properties for multiple nodes in a single transaction,
    /// acquiring write locks only once. This is dramatically faster than calling
    /// `insert_node()` repeatedly when updating many nodes.
    ///
    /// # Performance
    /// - Single nodes lock (vs N locks for N nodes)
    /// - Single property index lock (vs N locks)
    /// - ~1000x faster for large batches (187K nodes: 5min → < 1s)
    ///
    /// # Arguments
    /// * `updates` - Map of node_id -> properties to add/update
    pub fn batch_update_node_properties(
        &mut self,
        updates: HashMap<Uuid, HashMap<String, String>>,
    ) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }

        let start = std::time::Instant::now();
        let update_count = updates.len();
        trace!(update_count, "batch_update_node_properties starting");

        // Step 1: Get nodes lock once
        let mut nodes = write_lock(&self.nodes)?;

        // Step 2: Collect old and new properties for property index update
        let mut old_properties: Vec<(Uuid, HashMap<String, String>)> =
            Vec::with_capacity(updates.len());
        let mut new_properties: Vec<(Uuid, HashMap<String, String>)> =
            Vec::with_capacity(updates.len());

        // Step 3: Update nodes and track property changes
        for (node_id, props_to_add) in updates {
            if let Some(node) = nodes.get_mut(&node_id) {
                // Save old properties for this node (only keys we're updating)
                let mut old_props = HashMap::new();
                for key in props_to_add.keys() {
                    if let Some(old_value) = node.properties.get(key) {
                        old_props.insert(key.clone(), old_value.clone());
                    }
                }
                if !old_props.is_empty() {
                    old_properties.push((node_id, old_props));
                }

                // Intern new property strings
                let mut interned_props = HashMap::new();
                for (key, value) in &props_to_add {
                    let key_interned = self.string_interner.intern(key)?;
                    let value_interned = self.string_interner.intern(value)?;
                    interned_props.insert(key_interned.to_string(), value_interned.to_string());
                }

                // Update node properties
                node.properties.extend(interned_props.clone());
                new_properties.push((node_id, interned_props));
            }
        }

        // Step 4: Release nodes lock before updating indexes
        drop(nodes);

        // Step 5: Update property index once
        let mut property_index = write_lock(&self.node_property_index)?;

        // Remove old property index entries
        for (node_id, old_props) in old_properties {
            for (key, value) in old_props {
                let key_arc = self.string_interner.intern(&key)?;
                let value_arc = self.string_interner.intern(&value)?;
                if let Some(values) = property_index.get_mut(key_arc.as_ref())
                    && let Some(ids) = values.get_mut(value_arc.as_ref())
                {
                    ids.retain(|&id| id != node_id);
                }
            }
        }

        // Add new property index entries
        for (node_id, new_props) in new_properties {
            for (key, value) in new_props {
                let key_arc = self.string_interner.intern(&key)?;
                let value_arc = self.string_interner.intern(&value)?;
                property_index
                    .entry(key_arc)
                    .or_default()
                    .entry(value_arc)
                    .or_default()
                    .push(node_id);
            }
        }

        drop(property_index);

        self.invalidate_cache()?;

        trace!(elapsed = ?start.elapsed(), update_count, "batch_update_node_properties complete");
        Ok(())
    }

    /// Find edges by type (indexed)
    pub fn find_edges_by_type(&self, edge_type: EdgeType) -> Result<Vec<Edge>> {
        let indices: Vec<usize> = {
            let index = read_lock(&self.edge_type_index)?;
            index.get(&edge_type).cloned().unwrap_or_default()
        };
        if indices.is_empty() {
            return Ok(Vec::new());
        }
        let edges = read_lock(&self.edges)?;
        Ok(indices
            .iter()
            .filter_map(|&i| edges.get(i).cloned())
            .collect())
    }

    /// Get outgoing edges from a node
    pub fn get_outgoing_edges(&self, node_id: Uuid) -> Result<Vec<Edge>> {
        let edges = read_lock(&self.edges)?;
        let adj = read_lock(&self.outgoing_adj)?;
        Ok(adj
            .get(&node_id)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| edges.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Get incoming edges to a node
    pub fn get_incoming_edges(&self, node_id: Uuid) -> Result<Vec<Edge>> {
        let edges = read_lock(&self.edges)?;
        let adj = read_lock(&self.incoming_adj)?;
        Ok(adj
            .get(&node_id)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| edges.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Get neighbors of a node (nodes connected by edges)
    pub fn get_neighbors(&self, node_id: Uuid) -> Result<Vec<Node>> {
        let mut neighbor_ids: Vec<Uuid> = {
            let edges = read_lock(&self.edges)?;
            let outgoing = read_lock(&self.outgoing_adj)?;
            let incoming = read_lock(&self.incoming_adj)?;
            let mut ids = Vec::new();
            if let Some(indices) = outgoing.get(&node_id) {
                for &i in indices {
                    if let Some(edge) = edges.get(i) {
                        ids.push(edge.to);
                    }
                }
            }
            if let Some(indices) = incoming.get(&node_id) {
                for &i in indices {
                    if let Some(edge) = edges.get(i) {
                        ids.push(edge.from);
                    }
                }
            }
            ids
        };
        neighbor_ids.sort_unstable();
        neighbor_ids.dedup();

        let nodes = read_lock(&self.nodes)?;
        Ok(neighbor_ids
            .iter()
            .filter_map(|id| nodes.get(id).cloned())
            .collect())
    }

    /// Count nodes
    pub fn node_count(&self) -> usize {
        expect_read(&self.nodes).len()
    }

    /// Count edges
    pub fn edge_count(&self) -> usize {
        expect_read(&self.edges).len()
    }

    /// Remove all nodes associated with a file path (relative or absolute).
    pub fn remove_nodes_for_file(&mut self, file_path: &str) -> Result<usize> {
        let normalized = normalize_path_str(file_path);
        let ids_to_delete: HashSet<Uuid> = read_lock(&self.nodes)?
            .values()
            .filter(|n| node_matches_file(n, normalized.as_ref()))
            .map(|n| n.id)
            .collect();

        if ids_to_delete.is_empty() {
            return Ok(0);
        }

        {
            let mut nodes = write_lock(&self.nodes)?;
            for id in &ids_to_delete {
                if let Some(node) = nodes.remove(id) {
                    self.unindex_node(&node)?;
                }
            }
        }
        write_lock(&self.edges)?
            .retain(|e| !ids_to_delete.contains(&e.from) && !ids_to_delete.contains(&e.to));
        self.rebuild_edge_index();
        self.invalidate_cache()?;
        Ok(ids_to_delete.len())
    }

    /// Remove unused canonical include references after a complete update batch.
    /// Physical-file removal alone cannot own the lifetime of shared references.
    pub fn prune_unused_include_references(&mut self) -> Result<usize> {
        let unused: HashSet<Uuid> = {
            let nodes = read_lock(&self.nodes)?;
            let types = read_lock(&self.node_type_index)?;
            let edges = read_lock(&self.edges)?;
            let incoming = read_lock(&self.incoming_adj)?;
            types
                .get(&NodeType::Import)
                .into_iter()
                .flatten()
                .filter_map(|id| {
                    let node = nodes.get(id)?;
                    if !crate::pooled_references::is_c_include_reference(
                        *id,
                        node.name.as_str(),
                        node.node_type,
                        node.file_path.as_deref(),
                    ) {
                        return None;
                    }
                    let live = incoming.get(id).into_iter().flatten().any(|idx| {
                        edges.get(*idx).is_some_and(|edge| {
                            edge.edge_type == EdgeType::Uses && nodes.contains_key(&edge.from)
                        })
                    });
                    (!live).then_some(*id)
                })
                .collect()
        };
        if unused.is_empty() {
            return Ok(0);
        }
        let removed: Vec<Node> = {
            let mut nodes = write_lock(&self.nodes)?;
            unused.iter().filter_map(|id| nodes.remove(id)).collect()
        };
        // Batch each affected index bucket once, avoiding one full Import-list
        // retain per removed reference when many final users disappear together.
        let mut names = HashSet::new();
        let mut labels = HashSet::new();
        let mut properties = HashSet::new();
        for node in &removed {
            names.insert(node.name.as_str());
            if let Some(name) = node.qualified_name.as_deref() {
                names.insert(name);
            }
            for label in &node.labels {
                labels.insert(label.as_str());
            }
            for (key, value) in &node.properties {
                properties.insert((key.as_str(), value.as_str()));
            }
        }
        {
            let mut index = write_lock(&self.node_name_index)?;
            for name in names {
                if let Some(ids) = index.get_mut(name) {
                    ids.retain(|id| !unused.contains(id));
                }
            }
        }
        if let Some(ids) = write_lock(&self.node_type_index)?.get_mut(&NodeType::Import) {
            ids.retain(|id| !unused.contains(id));
        }
        {
            let mut index = write_lock(&self.node_label_index)?;
            for label in labels {
                if let Some(ids) = index.get_mut(label) {
                    ids.retain(|id| !unused.contains(id));
                }
            }
        }
        {
            let mut index = write_lock(&self.node_property_index)?;
            for (key, value) in properties {
                if let Some(values) = index.get_mut(key)
                    && let Some(ids) = values.get_mut(value)
                {
                    ids.retain(|id| !unused.contains(id));
                }
            }
        }
        write_lock(&self.edges)?
            .retain(|edge| !unused.contains(&edge.from) && !unused.contains(&edge.to));
        self.rebuild_edge_index();
        self.invalidate_cache()?;
        Ok(removed.len())
    }

    /// Build a symbol lookup index (`file::name` -> node ID).
    pub fn build_symbol_index(&self) -> HashMap<String, Uuid> {
        let mut index = HashMap::new();
        if let Ok(nodes) = self.all_nodes() {
            for node in nodes {
                if matches!(
                    node.node_type,
                    NodeType::Function
                        | NodeType::Class
                        | NodeType::Struct
                        | NodeType::Enum
                        | NodeType::Interface
                        | NodeType::Annotation
                        | NodeType::Variable
                        | NodeType::TypeAlias
                ) && let Some(file) = &node.file_path
                {
                    let key = format!(
                        "{}::{}",
                        normalize_path_str(file),
                        node.qualified_name.as_deref().unwrap_or(&node.name)
                    );
                    index.insert(key, node.id);
                }
            }
        }
        index
    }

    /// Check whether an edge already exists.
    pub fn has_edge(&self, from: Uuid, to: Uuid, edge_type: EdgeType) -> bool {
        let edges = expect_read(&self.edges);
        let adj = expect_read(&self.outgoing_adj);
        adj.get(&from)
            .map(|indices| {
                indices.iter().any(|&i| {
                    edges
                        .get(i)
                        .is_some_and(|e| e.to == to && e.edge_type == edge_type)
                })
            })
            .unwrap_or(false)
    }

    /// Remove edges of a given type (rebuilds adjacency indexes).
    pub fn strip_edges_by_type(&mut self, edge_type: EdgeType) -> Result<usize> {
        let removed = {
            let mut edges = write_lock(&self.edges)?;
            let before = edges.len();
            edges.retain(|e| e.edge_type != edge_type);
            before - edges.len()
        };
        if removed > 0 {
            self.rebuild_edge_index();
            self.invalidate_cache()?;
        }
        Ok(removed)
    }

    /// Remove edges referencing deleted nodes.
    pub fn prune_orphan_edges(&mut self) -> Result<()> {
        let node_ids: HashSet<Uuid> = expect_read(&self.nodes).keys().copied().collect();
        {
            let mut edges = expect_write(&self.edges);
            edges.retain(|e| node_ids.contains(&e.from) && node_ids.contains(&e.to));
        }
        self.rebuild_edge_index();
        self.invalidate_cache()?;
        Ok(())
    }

    /// Execute a cached query when possible.
    pub fn cached_query(&self, query: &str) -> Result<Vec<Node>> {
        let key = query.trim().to_ascii_lowercase();
        if let Some(cached) = read_lock(&self.query_cache)?.get(&key) {
            return Ok(cached.clone());
        }

        let results = crate::query::execute(self, query)?;
        write_lock(&self.query_cache)?.insert(key, results.clone());
        Ok(results)
    }

    /// Estimate memory usage in bytes (approximate).
    pub fn memory_estimate(&self) -> usize {
        let nodes = expect_read(&self.nodes);
        let edges = expect_read(&self.edges);
        let mut bytes = 0usize;
        for node in nodes.values() {
            bytes += node.name.len();
            bytes += node.qualified_name.as_ref().map(|s| s.len()).unwrap_or(0);
            bytes += node.file_path.as_ref().map(|s| s.len()).unwrap_or(0);
            bytes += node.labels.iter().map(|l| l.len()).sum::<usize>();
            bytes += node
                .properties
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>();
            bytes += std::mem::size_of::<Node>();
        }
        bytes += edges.len() * std::mem::size_of::<Edge>();
        bytes
    }

    /// Clear all data
    pub fn clear(&self) -> Result<()> {
        write_lock(&self.nodes)?.clear();
        write_lock(&self.edges)?.clear();
        write_lock(&self.node_name_index)?.clear();
        write_lock(&self.node_type_index)?.clear();
        write_lock(&self.node_label_index)?.clear();
        write_lock(&self.node_property_index)?.clear();
        write_lock(&self.edge_type_index)?.clear();
        write_lock(&self.outgoing_adj)?.clear();
        write_lock(&self.incoming_adj)?.clear();
        write_lock(&self.query_cache)?.clear();
        Ok(())
    }

    fn intern_node(&self, node: &mut Node) {
        let _ = self.string_interner.intern_shared(&mut node.name);
        if let Some(qn) = &mut node.qualified_name {
            let _ = self.string_interner.intern_shared(qn);
        }
        if let Some(sig) = &mut node.signature {
            let _ = self.string_interner.intern_shared(sig);
        }
        if let Some(rt) = &mut node.return_type {
            let _ = self.string_interner.intern_shared(rt);
        }
        if let Some(hash) = &mut node.code_hash {
            let _ = self.string_interner.intern_shared(hash);
        }
        if let Some(fp) = &mut node.file_path {
            let _ = self.string_interner.intern_shared(fp);
        }
        for label in &mut node.labels {
            let _ = self.string_interner.intern_string(label);
        }
        if !node.properties.is_empty() {
            let props: Vec<(String, String)> = node.properties.drain().collect();
            for (mut k, mut v) in props {
                let _ = self.string_interner.intern_string(&mut k);
                let _ = self.string_interner.intern_string(&mut v);
                node.properties.insert(k, v);
            }
        }
    }

    fn index_node(&self, node: &Node) -> Result<()> {
        self.index_nodes(std::slice::from_ref(node))
    }

    fn index_nodes<'a>(&self, nodes: impl IntoIterator<Item = &'a Node>) -> Result<()> {
        let start = std::time::Instant::now();

        let lock_start = std::time::Instant::now();
        let mut name_index = write_lock(&self.node_name_index)?;
        let mut type_index = write_lock(&self.node_type_index)?;
        let mut label_index = write_lock(&self.node_label_index)?;
        let mut property_index = write_lock(&self.node_property_index)?;
        trace!(elapsed = ?lock_start.elapsed(), "index_nodes: lock acquisition complete");

        let index_start = std::time::Instant::now();
        for node in nodes {
            // Intern strings once, share Arc across indexes (no clones!)
            let name_arc = self.string_interner.intern(&node.name)?;
            name_index
                .entry(name_arc) // Arc::clone is cheap (just pointer + refcount)
                .or_default()
                .push(node.id);

            if matches!(node.node_type, NodeType::Import | NodeType::Module)
                && let Some(qualified) = node
                    .qualified_name
                    .as_deref()
                    .filter(|q| *q != node.name.as_str())
            {
                let qualified = self.string_interner.intern(qualified)?;
                name_index.entry(qualified).or_default().push(node.id);
            }
            type_index.entry(node.node_type).or_default().push(node.id);

            for label in &node.labels {
                let label_arc = self.string_interner.intern(label)?;
                label_index.entry(label_arc).or_default().push(node.id);
            }

            for (key, value) in &node.properties {
                let key_arc = self.string_interner.intern(key)?;
                let value_arc = self.string_interner.intern(value)?;
                property_index
                    .entry(key_arc)
                    .or_default()
                    .entry(value_arc)
                    .or_default()
                    .push(node.id);
            }
        }
        trace!(elapsed = ?index_start.elapsed(), "index_nodes: index population complete");
        trace!(elapsed = ?start.elapsed(), "index_nodes complete");
        Ok(())
    }

    fn unindex_node(&self, node: &Node) -> Result<()> {
        {
            let mut name_index = write_lock(&self.node_name_index)?;
            if let Some(ids) = name_index.get_mut(node.name.as_str()) {
                ids.retain(|&x| x != node.id);
            }
            if matches!(node.node_type, NodeType::Import | NodeType::Module)
                && let Some(qualified) = node
                    .qualified_name
                    .as_deref()
                    .filter(|q| *q != node.name.as_str())
                && let Some(ids) = name_index.get_mut(qualified)
            {
                ids.retain(|&x| x != node.id);
            }
        }
        if let Some(ids) = write_lock(&self.node_type_index)?.get_mut(&node.node_type) {
            ids.retain(|&x| x != node.id);
        }
        if !node.labels.is_empty() {
            let mut label_index = write_lock(&self.node_label_index)?;
            for label in &node.labels {
                if let Some(ids) = label_index.get_mut(label.as_str()) {
                    ids.retain(|&x| x != node.id);
                }
            }
        }
        if !node.properties.is_empty() {
            let mut prop_index = write_lock(&self.node_property_index)?;
            for (key, value) in &node.properties {
                if let Some(values) = prop_index.get_mut(key.as_str())
                    && let Some(ids) = values.get_mut(value.as_str())
                {
                    ids.retain(|&x| x != node.id);
                }
            }
        }
        Ok(())
    }

    fn rebuild_edge_index(&self) {
        let edges = expect_read(&self.edges);
        let mut type_index: HashMap<EdgeType, Vec<usize>> = HashMap::new();
        let mut outgoing: HashMap<Uuid, Vec<usize>> = HashMap::new();
        let mut incoming: HashMap<Uuid, Vec<usize>> = HashMap::new();
        for (i, edge) in edges.iter().enumerate() {
            type_index.entry(edge.edge_type).or_default().push(i);
            outgoing.entry(edge.from).or_default().push(i);
            incoming.entry(edge.to).or_default().push(i);
        }
        *expect_write(&self.edge_type_index) = type_index;
        *expect_write(&self.outgoing_adj) = outgoing;
        *expect_write(&self.incoming_adj) = incoming;
    }

    fn invalidate_cache(&self) -> Result<()> {
        write_lock(&self.query_cache)?.clear();
        Ok(())
    }
}

impl Default for MemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphBackend for MemoryBackend {
    fn insert_node(&mut self, node: Node) -> Result<()> {
        let mut node = node;
        self.intern_node(&mut node);
        let id = node.id;
        {
            let mut store = write_lock(&self.nodes)?;
            if let Some(prev) = store.remove(&id) {
                self.unindex_node(&prev)?;
            }
            self.index_node(&node)?;
            store.insert(id, node);
        }
        self.invalidate_cache()?;
        Ok(())
    }

    fn get_node(&self, id: Uuid) -> Result<Option<Node>> {
        Ok(read_lock(&self.nodes)?.get(&id).cloned())
    }

    fn insert_edge(&mut self, edge: Edge) -> Result<()> {
        self.insert_edges_batch(vec![edge])
    }

    fn insert_nodes_batch(&mut self, nodes: Vec<Node>) -> Result<()> {
        MemoryBackend::insert_nodes_batch(self, nodes)
    }

    fn insert_edges_batch(&mut self, edges: Vec<Edge>) -> Result<()> {
        MemoryBackend::insert_edges_batch(self, edges)
    }

    fn delete_node(&mut self, id: Uuid) -> Result<()> {
        if let Some(node) = write_lock(&self.nodes)?.remove(&id) {
            self.unindex_node(&node)?;
            write_lock(&self.edges)?.retain(|e| e.from != id && e.to != id);
            self.rebuild_edge_index();
            self.invalidate_cache()?;
        }
        Ok(())
    }

    fn find_nodes(&self, filter: &str) -> Result<Vec<Node>> {
        self.find_nodes_by_name(filter)
    }

    fn query(&self, query: &str) -> Result<Vec<Node>> {
        self.cached_query(query)
    }
}

impl MemoryBackend {
    /// Stream nodes in batches to avoid loading all nodes into memory at once.
    ///
    /// Returns an iterator that yields batches of nodes. This is memory-efficient
    /// for large graphs as it only holds one batch in memory at a time.
    pub fn stream_nodes(&self, batch_size: usize) -> Result<NodeBatchIterator> {
        let ids: Vec<Uuid> = {
            let nodes = read_lock(&self.nodes)?;
            nodes.keys().copied().collect()
        };

        Ok(NodeBatchIterator {
            nodes: Arc::clone(&self.nodes),
            ids,
            batch_size,
            position: 0,
        })
    }

    /// Stream edges in batches to avoid loading all edges into memory at once.
    pub fn stream_edges(&self, batch_size: usize) -> Result<EdgeBatchIterator> {
        let total_edges = {
            let edges = read_lock(&self.edges)?;
            edges.len()
        };

        Ok(EdgeBatchIterator {
            edges: Arc::clone(&self.edges),
            batch_size,
            position: 0,
            total: total_edges,
        })
    }

    /// Stream nodes of a specific type in batches.
    pub fn stream_nodes_by_type(
        &self,
        node_type: NodeType,
        batch_size: usize,
    ) -> Result<NodeBatchIterator> {
        let ids: Vec<Uuid> = {
            let index = read_lock(&self.node_type_index)?;
            index.get(&node_type).cloned().unwrap_or_default()
        };

        Ok(NodeBatchIterator {
            nodes: Arc::clone(&self.nodes),
            ids,
            batch_size,
            position: 0,
        })
    }
}

/// Petgraph integration for graph algorithms
impl MemoryBackend {
    /// Convert the graph to a Petgraph DiGraph for running graph algorithms.
    ///
    /// Returns the graph and a mapping from UUID to NodeIndex for result lookup.
    pub fn to_petgraph(&self) -> Result<(DiGraph<Uuid, EdgeType>, HashMap<Uuid, NodeIndex>)> {
        let mut graph = DiGraph::new();
        let mut id_map = HashMap::new();

        // Add all nodes to the graph
        {
            let nodes = read_lock(&self.nodes)?;
            for uuid in nodes.keys() {
                let idx = graph.add_node(*uuid);
                id_map.insert(*uuid, idx);
            }
        }

        // Add all edges
        {
            let edges = read_lock(&self.edges)?;
            for edge in edges.iter() {
                if let (Some(&from_idx), Some(&to_idx)) =
                    (id_map.get(&edge.from), id_map.get(&edge.to))
                {
                    graph.add_edge(from_idx, to_idx, edge.edge_type);
                }
            }
        }

        Ok((graph, id_map))
    }

    /// Calculate PageRank scores using Petgraph's optimized algorithm.
    ///
    /// Much faster than custom implementation (< 1 second vs 17+ minutes on large graphs).
    #[deprecated(
        since = "0.1.0",
        note = "Use rgctl_analysis::CentralityAnalyzer for PageRank on large graphs"
    )]
    pub fn calculate_pagerank(
        &self,
        damping: f64,
        iterations: usize,
    ) -> Result<HashMap<Uuid, f64>> {
        use petgraph::algo::page_rank;

        let (graph, id_map) = self.to_petgraph()?;

        // Run Petgraph's optimized PageRank
        let scores = page_rank(&graph, damping, iterations);

        // Reverse map: NodeIndex -> Uuid -> score
        let reverse_map: HashMap<NodeIndex, Uuid> =
            id_map.iter().map(|(uuid, idx)| (*idx, *uuid)).collect();

        Ok(scores
            .iter()
            .enumerate()
            .filter_map(|(idx_raw, &score)| {
                let idx = NodeIndex::new(idx_raw);
                reverse_map.get(&idx).map(|uuid| (*uuid, score))
            })
            .collect())
    }
}

/// Iterator that yields batches of nodes
pub struct NodeBatchIterator {
    nodes: Arc<RwLock<HashMap<Uuid, Node>>>,
    ids: Vec<Uuid>,
    batch_size: usize,
    position: usize,
}

impl Iterator for NodeBatchIterator {
    type Item = Result<Vec<Node>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.position >= self.ids.len() {
            return None;
        }

        let end = (self.position + self.batch_size).min(self.ids.len());
        let batch_ids = &self.ids[self.position..end];
        self.position = end;

        let nodes_lock = match read_lock(&self.nodes) {
            Ok(lock) => lock,
            Err(e) => return Some(Err(e)),
        };

        let batch: Vec<Node> = batch_ids
            .iter()
            .filter_map(|id| nodes_lock.get(id).cloned())
            .collect();

        Some(Ok(batch))
    }
}

/// Iterator that yields batches of edges
pub struct EdgeBatchIterator {
    edges: Arc<RwLock<Vec<Edge>>>,
    batch_size: usize,
    position: usize,
    total: usize,
}

impl Iterator for EdgeBatchIterator {
    type Item = Result<Vec<Edge>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.position >= self.total {
            return None;
        }

        let edges_lock = match read_lock(&self.edges) {
            Ok(lock) => lock,
            Err(e) => return Some(Err(e)),
        };

        let end = (self.position + self.batch_size).min(self.total);
        let batch = edges_lock[self.position..end].to_vec();
        self.position = end;

        Some(Ok(batch))
    }
}

fn node_matches_file(node: &Node, file_path: &str) -> bool {
    let target = normalize_path_str(file_path);
    let matches_path = |path: &str| {
        let norm = normalize_path_str(path);
        norm == target || norm.ends_with(format!("/{target}").as_str())
    };

    if let Some(fp) = &node.file_path {
        return matches_path(fp);
    }
    if node.node_type == NodeType::File {
        return matches_path(&node.name);
    }
    false
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_query_cache_invalidated_on_insert_and_delete() {
        let mut backend = MemoryBackend::new();
        backend
            .insert_node(Node::new(NodeType::Function, "cached_fn".to_string()))
            .unwrap();

        let before = backend.cached_query("functions").unwrap();
        assert_eq!(before.len(), 1);

        let extra = Node::new(NodeType::Function, "new_fn".to_string());
        let extra_id = extra.id;
        backend.insert_node(extra).unwrap();

        let after_insert = backend.cached_query("functions").unwrap();
        assert_eq!(after_insert.len(), 2);

        backend.delete_node(extra_id).unwrap();
        let after_delete = backend.cached_query("functions").unwrap();
        assert_eq!(after_delete.len(), 1);
    }

    #[test]
    fn test_create_backend() {
        let backend = MemoryBackend::new();
        assert_eq!(backend.node_count(), 0);
        assert_eq!(backend.edge_count(), 0);
    }

    #[test]
    fn test_insert_and_get_node() {
        let mut backend = MemoryBackend::new();
        let node = Node::new(NodeType::Function, "test".to_string());
        let id = node.id;

        backend.insert_node(node.clone()).unwrap();
        assert_eq!(backend.node_count(), 1);

        let retrieved = backend.get_node(id).unwrap();
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().name, "test");
    }

    #[test]
    fn test_insert_edge() {
        let mut backend = MemoryBackend::new();
        let node1 = Node::new(NodeType::Function, "func1".to_string());
        let node2 = Node::new(NodeType::Function, "func2".to_string());
        let id1 = node1.id;
        let id2 = node2.id;

        backend.insert_node(node1).unwrap();
        backend.insert_node(node2).unwrap();

        let edge = Edge::new(id1, id2, EdgeType::Calls);
        backend.insert_edge(edge).unwrap();

        assert_eq!(backend.edge_count(), 1);
        assert_eq!(
            backend.find_edges_by_type(EdgeType::Calls).unwrap().len(),
            1
        );
    }

    #[test]
    fn test_edge_topology_typed() {
        let mut backend = MemoryBackend::new();
        let n1 = Node::new(NodeType::Function, "a".to_string());
        let n2 = Node::new(NodeType::Function, "b".to_string());
        let id1 = n1.id;
        let id2 = n2.id;
        backend.insert_node(n1).unwrap();
        backend.insert_node(n2).unwrap();
        backend
            .insert_edge(Edge::new(id1, id2, EdgeType::Calls))
            .unwrap();

        let typed = backend.edge_topology_typed().unwrap();
        assert_eq!(typed.len(), 1);
        assert_eq!(typed[0], (id1, id2, EdgeType::Calls));
    }

    #[test]
    fn test_find_nodes_by_name() {
        let mut backend = MemoryBackend::new();
        let node1 = Node::new(NodeType::Function, "test".to_string());
        let node2 = Node::new(NodeType::Function, "test".to_string());
        let node3 = Node::new(NodeType::Function, "other".to_string());

        backend.insert_node(node1).unwrap();
        backend.insert_node(node2).unwrap();
        backend.insert_node(node3).unwrap();

        let results = backend.find_nodes_by_name("test").unwrap();
        assert_eq!(results.len(), 2);

        let results = backend.find_nodes_by_name("other").unwrap();
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_find_nodes_by_type() {
        let mut backend = MemoryBackend::new();
        backend
            .insert_node(Node::new(NodeType::Function, "func1".to_string()))
            .unwrap();
        backend
            .insert_node(Node::new(NodeType::Function, "func2".to_string()))
            .unwrap();
        backend
            .insert_node(Node::new(NodeType::Class, "Class1".to_string()))
            .unwrap();

        let functions = backend.find_nodes_by_type(NodeType::Function).unwrap();
        assert_eq!(functions.len(), 2);

        let classes = backend.find_nodes_by_type(NodeType::Class).unwrap();
        assert_eq!(classes.len(), 1);
    }

    #[test]
    fn test_find_nodes_by_label() {
        let mut backend = MemoryBackend::new();
        let mut node = Node::new(NodeType::Class, "UserService".to_string());
        node.labels.push("soa:service".to_string());
        backend.insert_node(node).unwrap();

        let results = backend.find_nodes_by_label("soa:service").unwrap();
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_query_by_label_performance_index() {
        let mut backend = MemoryBackend::new();
        for i in 0..1000 {
            let mut node = Node::new(NodeType::Class, format!("Service{i}"));
            node.labels.push("react:component".to_string());
            backend.insert_node(node).unwrap();
        }
        for i in 0..1000 {
            backend
                .insert_node(Node::new(NodeType::Function, format!("fn{i}")))
                .unwrap();
        }

        let start = std::time::Instant::now();
        let results = backend.find_nodes_by_label("react:component").unwrap();
        let duration = start.elapsed();
        assert_eq!(results.len(), 1000);
        assert!(duration < std::time::Duration::from_millis(50));
    }

    #[test]
    fn test_get_neighbors() {
        let mut backend = MemoryBackend::new();
        let node1 = Node::new(NodeType::Function, "func1".to_string());
        let node2 = Node::new(NodeType::Function, "func2".to_string());
        let node3 = Node::new(NodeType::Function, "func3".to_string());
        let id1 = node1.id;
        let id2 = node2.id;
        let id3 = node3.id;

        backend.insert_node(node1).unwrap();
        backend.insert_node(node2).unwrap();
        backend.insert_node(node3).unwrap();

        backend
            .insert_edge(Edge::new(id1, id2, EdgeType::Calls))
            .unwrap();
        backend
            .insert_edge(Edge::new(id1, id3, EdgeType::Calls))
            .unwrap();

        let neighbors = backend.get_neighbors(id1).unwrap();
        assert_eq!(neighbors.len(), 2);
    }

    #[test]
    fn test_delete_node() {
        let mut backend = MemoryBackend::new();
        let node = Node::new(NodeType::Function, "test".to_string());
        let id = node.id;

        backend.insert_node(node).unwrap();
        assert_eq!(backend.node_count(), 1);

        backend.delete_node(id).unwrap();
        assert_eq!(backend.node_count(), 0);
    }

    #[test]
    fn test_remove_nodes_for_file() {
        let mut backend = MemoryBackend::new();
        let mut node = Node::new(NodeType::Function, "main".to_string());
        node.file_path = Some(crate::schema::SharedStr::from("src/main.rs"));
        backend.insert_node(node).unwrap();
        backend
            .insert_node(
                Node::new(NodeType::File, "src/main.rs".to_string())
                    .with_file_path("src/main.rs".to_string()),
            )
            .unwrap();

        let removed = backend.remove_nodes_for_file("src/main.rs").unwrap();
        assert_eq!(removed, 2);
        assert_eq!(backend.node_count(), 0);
    }

    #[test]
    fn test_clear() {
        let mut backend = MemoryBackend::new();
        backend
            .insert_node(Node::new(NodeType::Function, "func1".to_string()))
            .unwrap();
        backend
            .insert_node(Node::new(NodeType::Function, "func2".to_string()))
            .unwrap();

        assert_eq!(backend.node_count(), 2);

        backend.clear().unwrap();
        assert_eq!(backend.node_count(), 0);
        assert_eq!(backend.edge_count(), 0);
    }

    #[test]
    fn test_insert_nodes_batch() {
        let mut backend = MemoryBackend::new();
        let nodes: Vec<_> = (0..100)
            .map(|i| Node::new(NodeType::Function, format!("fn{i}")))
            .collect();
        backend.insert_nodes_batch(nodes).unwrap();
        assert_eq!(backend.node_count(), 100);
    }

    #[test]
    fn test_insert_edges_batch() {
        let mut backend = MemoryBackend::new();
        let n1 = Node::new(NodeType::Function, "a".to_string());
        let n2 = Node::new(NodeType::Function, "b".to_string());
        let id1 = n1.id;
        let id2 = n2.id;
        backend.insert_nodes_batch(vec![n1, n2]).unwrap();

        backend
            .insert_edges_batch(vec![
                Edge::new(id1, id2, EdgeType::Calls),
                Edge::new(id2, id1, EdgeType::Calls),
            ])
            .unwrap();
        assert_eq!(backend.edge_count(), 2);
    }

    #[test]
    fn test_find_nodes_by_property() {
        let mut backend = MemoryBackend::new();
        backend
            .insert_node(
                Node::new(NodeType::Function, "main".to_string())
                    .with_property("repo".into(), "api".into()),
            )
            .unwrap();
        backend
            .insert_node(
                Node::new(NodeType::Function, "other".to_string())
                    .with_property("repo".into(), "web".into()),
            )
            .unwrap();

        let api_nodes = backend.find_nodes_by_property("repo", "api").unwrap();
        assert_eq!(api_nodes.len(), 1);
        assert_eq!(api_nodes[0].name, "main");
    }

    #[test]
    fn get_neighbors_dedupes_bidirectional_edges() {
        let mut backend = MemoryBackend::new();
        let n1 = Node::new(NodeType::Function, "a");
        let n2 = Node::new(NodeType::Function, "b");
        let id1 = n1.id;
        let id2 = n2.id;
        backend.insert_nodes_batch(vec![n1, n2]).unwrap();
        backend
            .insert_edges_batch(vec![
                Edge::new(id1, id2, EdgeType::Calls),
                Edge::new(id2, id1, EdgeType::Calls),
            ])
            .unwrap();
        let neighbors = backend.get_neighbors(id1).unwrap();
        assert_eq!(neighbors.len(), 1);
        assert_eq!(neighbors[0].id, id2);
    }

    #[test]
    fn remove_nodes_for_file_batch_deletes() {
        let mut backend = MemoryBackend::new();
        let keep = Node::new(NodeType::Function, "keep").with_file_path("a.rs");
        let drop1 = Node::new(NodeType::Function, "d1").with_file_path("b.rs");
        let drop2 = Node::new(NodeType::Function, "d2").with_file_path("b.rs");
        let keep_id = keep.id;
        let drop1_id = drop1.id;
        backend
            .insert_nodes_batch(vec![keep, drop1, drop2])
            .unwrap();
        backend
            .insert_edges_batch(vec![
                Edge::new(keep_id, drop1_id, EdgeType::Calls),
                Edge::new(drop1_id, keep_id, EdgeType::Calls),
            ])
            .unwrap();
        let removed = backend.remove_nodes_for_file("b.rs").unwrap();
        assert_eq!(removed, 2);
        assert_eq!(backend.node_count(), 1);
        assert_eq!(backend.edge_count(), 0);
    }

    #[test]
    fn insert_nodes_batch_does_not_duplicate_existing_uuid_in_indexes() {
        let mut backend = MemoryBackend::new();
        let shared = Node::new(NodeType::Import, "stdio.h").with_file_path("<include>");
        let id = shared.id;
        backend.insert_nodes_batch(vec![shared.clone()]).unwrap();
        backend.insert_nodes_batch(vec![shared]).unwrap();
        let by_type = backend.find_node_ids_by_type(NodeType::Import).unwrap();
        assert_eq!(by_type, vec![id]);
        let by_name = backend.find_nodes_by_name("stdio.h").unwrap();
        assert_eq!(by_name.len(), 1);
    }
}
