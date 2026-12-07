//! Streaming log-structured compaction of a columnar snapshot with a delta segment.
//!
//! Pass 1 filters base nodes by invalidated file paths and appends delta nodes while
//! updating name/type indexes. Pass 2 streams base edges without building a full
//! topology `Vec`, keeping only endpoints present in the alive set.
//! Output is written to a temp path then atomically renamed.

use crate::columnar_snapshot::{
    ColumnarGraphMmap, StringPool, encode_edge_pad, find_node_row_index, merge_duplicate_edge_pad,
    write_columnar_assembled_csr,
};
use crate::csr::{CodeGraphCsr, edge_type_from_u8, edge_type_to_u8};
use crate::normalize_path_str;
use crate::schema::{Edge, EdgeType, Node};
use crate::snapshot::MmappedGraphSnapshot;
use memmap2::Mmap;
use rgctl_error::{Error, Result};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

/// Extracted changes to merge into a base columnar snapshot.
#[derive(Debug, Default)]
pub struct DeltaSegment {
    /// Repo-relative (or normalized) file paths whose nodes must be dropped from the base.
    pub invalidated_files: HashSet<String>,
    /// Freshly extracted nodes from added/changed files.
    pub new_nodes: Vec<Node>,
    /// Freshly extracted edges from the delta extract (and optional relation rebuild).
    pub new_edges: Vec<Edge>,
}

impl DeltaSegment {
    /// Create an empty delta.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a path as invalidated (normalized separators).
    pub fn invalidate_file(&mut self, path: impl AsRef<str>) {
        self.invalidated_files
            .insert(normalize_path_str(path.as_ref()).into_owned());
    }
}

/// Compacts a base [`ColumnarGraphMmap`] with a [`DeltaSegment`] into a new snapshot file.
pub struct GraphCompactor<'a> {
    base: &'a ColumnarGraphMmap,
    delta: DeltaSegment,
}

/// Statistics from a compaction run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactStats {
    /// Nodes kept from the base snapshot.
    pub nodes_kept: usize,
    /// Nodes dropped by file invalidation or pooled-reference liveness cleanup.
    pub nodes_dropped: usize,
    /// Nodes appended from the delta.
    pub nodes_from_delta: usize,
    /// Edges kept from the base snapshot.
    pub edges_kept: usize,
    /// Edges dropped (endpoint not alive).
    pub edges_dropped: usize,
    /// Edges appended from the delta.
    pub edges_from_delta: usize,
    /// Content digest of the written snapshot.
    pub content_digest: String,
}

enum CompactNodeSource {
    Base(usize),
    Delta(usize),
}

struct CompactNodeEntry {
    id: Uuid,
    source: CompactNodeSource,
}

fn node_alive(entries: &[CompactNodeEntry], id: Uuid) -> bool {
    entries.binary_search_by_key(&id, |entry| entry.id).is_ok()
}

fn source_is_base(entries: &[CompactNodeEntry], id: Uuid) -> bool {
    entries
        .binary_search_by_key(&id, |entry| entry.id)
        .ok()
        .is_some_and(|i| matches!(entries[i].source, CompactNodeSource::Base(_)))
}

/// Prefer `Delta` over `Base` when the same UUID appears twice (e.g. `<external>` stubs).
fn dedupe_entries_prefer_delta(entries: &mut Vec<CompactNodeEntry>) {
    if entries.len() < 2 {
        return;
    }
    entries.sort_by_key(|entry| entry.id);
    let mut out: Vec<CompactNodeEntry> = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        if let Some(last) = out.last_mut()
            && last.id == entry.id
        {
            if matches!(entry.source, CompactNodeSource::Delta(_)) {
                *last = entry;
            }
            continue;
        }
        out.push(entry);
    }
    *entries = out;
}

fn dedupe_sorted_edges(edge_meta: &mut Vec<(Uuid, Uuid, u8, [u8; 7])>) {
    edge_meta.sort_by_key(|e| (e.0, e.1, e.2, e.3));
    edge_meta.dedup_by(|dup, kept| {
        let same = dup.0 == kept.0 && dup.1 == kept.1 && dup.2 == kept.2;
        if same {
            merge_duplicate_edge_pad(&mut kept.3, dup.3);
        }
        same
    });
}

impl<'a> GraphCompactor<'a> {
    /// Create a compactor over a live mmap and owned delta.
    pub fn new(base: &'a ColumnarGraphMmap, delta: DeltaSegment) -> Self {
        Self { base, delta }
    }

    /// Compute liveness using the same merged-edge eligibility as final output.
    /// CSR limits base work to incoming Uses of candidate references; legacy
    /// snapshots stream their edge table once. No node extensions are decoded.
    fn unused_include_references(
        &self,
        entries: &[CompactNodeEntry],
    ) -> Result<rustc_hash::FxHashSet<Uuid>> {
        let mut unused = rustc_hash::FxHashSet::default();
        for entry in entries {
            let candidate = match entry.source {
                CompactNodeSource::Base(idx) => {
                    let kind = self.base.node_type_at(idx)?;
                    if kind != crate::schema::NodeType::Import {
                        continue;
                    }
                    crate::pooled_references::is_c_include_reference(
                        entry.id,
                        self.base.node_name_str(idx)?,
                        kind,
                        self.base.node_file_path_str(idx)?,
                    )
                }
                CompactNodeSource::Delta(idx) => {
                    let node = &self.delta.new_nodes[idx];
                    crate::pooled_references::is_c_include_reference(
                        node.id,
                        node.name.as_str(),
                        node.node_type,
                        node.file_path.as_deref(),
                    )
                }
            };
            if candidate {
                unused.insert(entry.id);
            }
        }
        if unused.is_empty() {
            return Ok(unused);
        }
        if let Some(csr) = self.base.csr() {
            // A replacement delta File has the same UUID, but its old Uses must
            // not keep a reference alive. Only retained Base sources qualify.
            let mut live = Vec::new();
            for id in &unused {
                let Some(idx) = self.base.find_node_index(*id) else {
                    continue;
                };
                for source in csr.in_neighbors_of_type(idx as u32, EdgeType::Uses) {
                    if source_is_base(entries, self.base.node_id_at(*source as usize)?) {
                        live.push(*id);
                        break;
                    }
                }
            }
            for id in live {
                unused.remove(&id);
            }
        } else {
            self.base.for_each_edge(|from, to, kind| {
                if kind == EdgeType::Uses && unused.contains(&to) && source_is_base(entries, from) {
                    unused.remove(&to);
                }
                Ok(())
            })?;
        }
        for edge in &self.delta.new_edges {
            if edge.edge_type == EdgeType::Uses
                && unused.contains(&edge.to)
                && node_alive(entries, edge.from)
            {
                unused.remove(&edge.to);
            }
        }
        Ok(unused)
    }

    /// Compact to `output_path` via a sibling `.tmp` file and atomic rename.
    ///
    /// Base nodes copy extension bytes from mmap without bincode re-encode; delta nodes
    /// are encoded normally. Scratch dir is unused (kept for API stability).
    pub fn compact_to_path(self, output_path: &Path, _scratch_dir: &Path) -> Result<CompactStats> {
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut stats = CompactStats::default();
        let mut entries = Vec::new();
        let mut callable_sets = rustc_hash::FxHashSet::default();

        for idx in 0..self.base.node_count() {
            if self
                .base
                .node_invalidated_at(idx, &self.delta.invalidated_files)?
            {
                stats.nodes_dropped += 1;
                continue;
            }
            let row_id = self.base.node_id_at(idx)?;
            if self.base.node_type_at(idx)? == crate::schema::NodeType::CallableSet
                && self.base.node_file_path_str(idx)?.is_none()
            {
                callable_sets.insert(row_id);
            }
            entries.push(CompactNodeEntry {
                id: row_id,
                source: CompactNodeSource::Base(idx),
            });
            stats.nodes_kept += 1;
        }

        for (i, node) in self.delta.new_nodes.iter().enumerate() {
            entries.push(CompactNodeEntry {
                id: node.id,
                source: CompactNodeSource::Delta(i),
            });
            stats.nodes_from_delta += 1;
        }
        dedupe_entries_prefer_delta(&mut entries);

        let unused = self.unused_include_references(&entries)?;
        entries.retain(|entry| {
            if !unused.contains(&entry.id) {
                return true;
            }
            match entry.source {
                CompactNodeSource::Base(_) => stats.nodes_kept -= 1,
                CompactNodeSource::Delta(_) => stats.nodes_from_delta -= 1,
            }
            stats.nodes_dropped += 1;
            false
        });

        let mut hasher = blake3::Hasher::new();
        let mut strings = StringPool::new();
        let mut node_rows = Vec::with_capacity(entries.len());
        let mut extensions_blob = Vec::new();
        let mut name_index = std::collections::HashMap::new();
        let mut type_index = std::collections::HashMap::new();
        let mut scratch = Vec::with_capacity(512);

        for entry in &entries {
            match entry.source {
                CompactNodeSource::Base(idx) => {
                    self.base.append_node_for_build(
                        idx,
                        &mut hasher,
                        &mut strings,
                        &mut extensions_blob,
                        &mut name_index,
                        &mut type_index,
                        &mut node_rows,
                        &mut scratch,
                    )?;
                }
                CompactNodeSource::Delta(i) => {
                    let node = &self.delta.new_nodes[i];
                    crate::columnar_snapshot::append_node_columnar(
                        node,
                        &mut hasher,
                        &mut strings,
                        &mut extensions_blob,
                        &mut name_index,
                        &mut type_index,
                        &mut node_rows,
                        &mut scratch,
                    )?;
                }
            }
        }

        // Source-site edges are replaced when their caller is re-extracted.
        // A shared callable set's outgoing Calls encode membership, contributed
        // by the target declaration. Refresh only that member on a partial edit.
        let mut edge_meta: Vec<(Uuid, Uuid, u8, [u8; 7])> = Vec::new();
        self.base
            .for_each_edge_with_pad(|from, to, edge_type, pad| {
                let (owner, other) =
                    if edge_type == EdgeType::Calls && callable_sets.contains(&from) {
                        (to, from)
                    } else {
                        (from, to)
                    };
                if source_is_base(&entries, owner) && node_alive(&entries, other) {
                    edge_meta.push((from, to, edge_type_to_u8(edge_type), pad));
                    stats.edges_kept += 1;
                } else {
                    stats.edges_dropped += 1;
                }
                Ok(())
            })?;

        for edge in &self.delta.new_edges {
            if node_alive(&entries, edge.from) && node_alive(&entries, edge.to) {
                edge_meta.push((
                    edge.from,
                    edge.to,
                    edge_type_to_u8(edge.edge_type),
                    encode_edge_pad(edge),
                ));
                stats.edges_from_delta += 1;
            }
        }

        dedupe_sorted_edges(&mut edge_meta);

        let mut indexed_edges = Vec::with_capacity(edge_meta.len());
        let mut cached_from: Option<([u8; 16], u32)> = None;
        for (from, to, edge_type, pad) in edge_meta {
            let from_bytes = *from.as_bytes();
            let src = match cached_from {
                Some((prev, idx)) if prev == from_bytes => idx,
                _ => {
                    let Some(idx) = find_node_row_index(&node_rows, &from_bytes) else {
                        continue;
                    };
                    cached_from = Some((from_bytes, idx));
                    idx
                }
            };
            let Some(dst) = find_node_row_index(&node_rows, to.as_bytes()) else {
                continue;
            };
            let canonical = Edge::new(from, to, edge_type_from_u8(edge_type)?);
            hasher.update(&crate::columnar_snapshot::edge_digest_bytes(&canonical)?);
            indexed_edges.push((src, dst, edge_type, pad));
        }

        let content_digest = hasher.finalize().to_hex().to_string();
        stats.content_digest = content_digest.clone();
        let (csr, sparse_pads) =
            CodeGraphCsr::from_indexed_edges_with_pads(node_rows.len(), &indexed_edges);
        drop(indexed_edges);

        let tmp_path = output_path.with_extension("bin.tmp");
        write_columnar_assembled_csr(
            &tmp_path,
            &node_rows,
            &csr,
            &sparse_pads,
            &strings,
            &extensions_blob,
            &name_index,
            &type_index,
            &content_digest,
        )?;

        if cfg!(windows) && output_path.exists() {
            let _ = std::fs::remove_file(output_path);
        }
        std::fs::rename(&tmp_path, output_path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp_path);
        })?;

        Ok(stats)
    }
}

/// Open a columnar snapshot from `path`, compact with `delta`, write atomically.
pub fn compact_snapshot_file(
    base_path: &Path,
    delta: DeltaSegment,
    output_path: &Path,
    scratch_dir: &Path,
) -> Result<CompactStats> {
    let file = File::open(base_path)?;
    // SAFETY: snapshot file is read-only for the duration of compaction; mapping covers
    // the on-disk columnar bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file)? });
    let base = ColumnarGraphMmap::open(mmap)?;
    GraphCompactor::new(&base, delta).compact_to_path(output_path, scratch_dir)
}

/// Compact the default repo snapshot in place (via temp + rename).
pub fn compact_repo_snapshot(repo_root: &Path, delta: DeltaSegment) -> Result<CompactStats> {
    let snapshot_path = MmappedGraphSnapshot::default_path(repo_root);
    if !snapshot_path.exists() {
        return Err(Error::NotFound(format!(
            "snapshot not found at {}",
            snapshot_path.display()
        )));
    }
    let scratch = repo_root.join(".rgctl").join("compact-scratch");
    compact_snapshot_file(&snapshot_path, delta, &snapshot_path, &scratch)
}
#[cfg(test)]
use crate::schema::NodeType;

#[cfg(test)]
fn node_matches_invalidated(node: &Node, invalidated: &HashSet<String>) -> bool {
    let path = match (&node.file_path, node.node_type == NodeType::File) {
        (Some(fp), _) => fp.as_ref(),
        (None, true) => node.name.as_str(),
        _ => return false,
    };
    node_matches_invalidated_path(Some(path), node.name.as_str(), node.node_type, invalidated)
}

#[cfg(test)]
fn node_matches_invalidated_path(
    file_path: Option<&str>,
    name: &str,
    node_type: NodeType,
    invalidated: &HashSet<String>,
) -> bool {
    let path = match (file_path, node_type == NodeType::File) {
        (Some(fp), _) => fp,
        (None, true) => name,
        _ => return false,
    };

    let norm = normalize_path_str(path);
    if invalidated.contains(norm.as_ref()) {
        return true;
    }

    norm.rsplit_once('/')
        .is_some_and(|(_, basename)| invalidated.contains(basename))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{EdgeType, NodeType};
    use crate::write_columnar_from_nodes_edges;
    use tempfile::TempDir;

    #[test]
    fn compact_drops_invalidated_file_and_appends_delta() {
        let keep = Node::new(NodeType::Function, "keep").with_file_path("a.rs");
        let drop_n = Node::new(NodeType::Function, "drop_me").with_file_path("b.rs");
        let keep_id = keep.id;
        let drop_id = drop_n.id;
        let e_keep = Edge::new(keep_id, keep_id, EdgeType::Calls);
        let e_drop = Edge::new(keep_id, drop_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        write_columnar_from_nodes_edges(vec![keep, drop_n], vec![e_keep, e_drop], &base_path)
            .unwrap();

        let replacement = Node::new(NodeType::Function, "fresh").with_file_path("b.rs");
        let fresh_id = replacement.id;
        let mut delta = DeltaSegment::new();
        delta.invalidate_file("b.rs");
        delta.new_nodes.push(replacement);
        delta
            .new_edges
            .push(Edge::new(keep_id, fresh_id, EdgeType::Calls));

        let out = tmp.path().join("out.bin");
        let scratch = tmp.path().join("scratch");
        let stats = compact_snapshot_file(&base_path, delta, &out, &scratch).unwrap();

        assert_eq!(stats.nodes_kept, 1);
        assert_eq!(stats.nodes_dropped, 1);
        assert_eq!(stats.nodes_from_delta, 1);
        assert_eq!(stats.edges_kept, 1); // self-call on keep
        assert!(stats.edges_dropped >= 1);
        assert_eq!(stats.edges_from_delta, 1);

        let file = File::open(&out).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.node_count(), 2);
        let names: Vec<_> = (0..col.node_count())
            .map(|i| col.materialize_node_at(i).unwrap().name.to_string())
            .collect();
        assert!(names.iter().any(|n| n == "keep"));
        assert!(names.iter().any(|n| n == "fresh"));
        assert!(!names.iter().any(|n| n == "drop_me"));

        assert_eq!(col.find_nodes_by_name("fresh").unwrap().len(), 1);
        assert!(col.find_nodes_by_name("drop_me").unwrap().is_empty());
    }

    #[test]
    fn node_matches_invalidated_basename() {
        let node = Node::new(NodeType::Function, "foo").with_file_path("src/deep/b.rs");
        let mut invalidated = HashSet::new();
        invalidated.insert("b.rs".to_string());
        assert!(node_matches_invalidated(&node, &invalidated));
    }

    #[test]
    fn cross_file_call_edge_survives_callee_file_reextract() {
        let main_fn = Node::new(NodeType::Function, "main").with_file_path("main.rs");
        let login = Node::new(NodeType::Function, "login").with_file_path("auth.rs");
        let main_id = main_fn.id;
        let login_id = login.id;
        let call = Edge::new(main_id, login_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        write_columnar_from_nodes_edges(vec![main_fn, login], vec![call], &base_path).unwrap();

        let login_reextracted = Node::new(NodeType::Function, "login").with_file_path("auth.rs");
        assert_eq!(login_reextracted.id, login_id);

        let mut delta = DeltaSegment::new();
        delta.invalidate_file("auth.rs");
        delta.new_nodes.push(login_reextracted);
        delta
            .new_edges
            .push(Edge::new(main_id, login_id, EdgeType::Calls));

        let out = tmp.path().join("out.bin");
        let scratch = tmp.path().join("scratch");
        let stats = compact_snapshot_file(&base_path, delta, &out, &scratch).unwrap();
        assert_eq!(stats.edges_dropped, 0, "main→login must survive re-extract");

        let file = File::open(&out).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let mut found = false;
        col.for_each_edge(|from, to, edge_type| {
            if from == main_id && to == login_id && edge_type == EdgeType::Calls {
                found = true;
            }
            Ok(())
        })
        .unwrap();
        assert!(found);
        let mut call_count = 0usize;
        col.for_each_edge(|from, to, edge_type| {
            if from == main_id && to == login_id && edge_type == EdgeType::Calls {
                call_count += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(call_count, 1, "kept-base + delta must not duplicate CALL");
    }

    #[test]
    fn intra_file_call_deletion_with_stable_ids_drops_omitted_edge() {
        let ship = Node::new(NodeType::Function, "calculateShipping").with_file_path("ship.rs");
        let total = Node::new(NodeType::Function, "getCartItemTotal").with_file_path("ship.rs");
        let free = Node::new(NodeType::Function, "isFreeShipping").with_file_path("ship.rs");
        let ship_id = ship.id;
        let total_id = total.id;
        let free_id = free.id;
        let e_total = Edge::new(ship_id, total_id, EdgeType::Calls);
        let e_free = Edge::new(ship_id, free_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        write_columnar_from_nodes_edges(vec![ship, total, free], vec![e_total, e_free], &base_path)
            .unwrap();

        // Same deterministic IDs; only the total call remains in the new extract.
        let ship2 = Node::new(NodeType::Function, "calculateShipping").with_file_path("ship.rs");
        let total2 = Node::new(NodeType::Function, "getCartItemTotal").with_file_path("ship.rs");
        let free2 = Node::new(NodeType::Function, "isFreeShipping").with_file_path("ship.rs");
        assert_eq!(ship2.id, ship_id);
        assert_eq!(total2.id, total_id);
        assert_eq!(free2.id, free_id);

        let mut delta = DeltaSegment::new();
        delta.invalidate_file("ship.rs");
        delta.new_nodes.extend([ship2, total2, free2]);
        delta
            .new_edges
            .push(Edge::new(ship_id, total_id, EdgeType::Calls));

        let out = tmp.path().join("out.bin");
        let scratch = tmp.path().join("scratch");
        compact_snapshot_file(&base_path, delta, &out, &scratch).unwrap();

        let file = File::open(&out).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let mut calls = Vec::new();
        col.for_each_edge(|from, to, edge_type| {
            if from == ship_id && edge_type == EdgeType::Calls {
                calls.push(to);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![total_id],
            "deleted CALL must not resurrect via alive IDs"
        );
    }

    #[test]
    fn surviving_intra_file_call_not_duplicated() {
        let a = Node::new(NodeType::Function, "a").with_file_path("f.rs");
        let b = Node::new(NodeType::Function, "b").with_file_path("f.rs");
        let a_id = a.id;
        let b_id = b.id;
        let call = Edge::new(a_id, b_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        write_columnar_from_nodes_edges(vec![a, b], vec![call.clone()], &base_path).unwrap();

        let a2 = Node::new(NodeType::Function, "a").with_file_path("f.rs");
        let b2 = Node::new(NodeType::Function, "b").with_file_path("f.rs");
        let mut delta = DeltaSegment::new();
        delta.invalidate_file("f.rs");
        delta.new_nodes.extend([a2, b2]);
        delta.new_edges.push(call);

        let out = tmp.path().join("out.bin");
        let scratch = tmp.path().join("scratch");
        compact_snapshot_file(&base_path, delta, &out, &scratch).unwrap();

        let file = File::open(&out).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let mut n = 0usize;
        col.for_each_edge(|from, to, edge_type| {
            if from == a_id && to == b_id && edge_type == EdgeType::Calls {
                n += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn callee_rename_drops_stale_cross_file_edge() {
        let main_fn = Node::new(NodeType::Function, "main").with_file_path("main.rs");
        let login = Node::new(NodeType::Function, "login").with_file_path("auth.rs");
        let main_id = main_fn.id;
        let login_id = login.id;
        let call = Edge::new(main_id, login_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        write_columnar_from_nodes_edges(vec![main_fn, login], vec![call], &base_path).unwrap();

        let authenticate = Node::new(NodeType::Function, "authenticate").with_file_path("auth.rs");
        assert_ne!(authenticate.id, login_id);

        let mut delta = DeltaSegment::new();
        delta.invalidate_file("auth.rs");
        delta.new_nodes.push(authenticate);

        let out = tmp.path().join("out.bin");
        let scratch = tmp.path().join("scratch");
        let stats = compact_snapshot_file(&base_path, delta, &out, &scratch).unwrap();
        assert!(stats.edges_dropped >= 1, "stale main→login edge must drop");

        let file = File::open(&out).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let mut stale_call = false;
        col.for_each_edge(|from, to, edge_type| {
            if from == main_id && to == login_id && edge_type == EdgeType::Calls {
                stale_call = true;
            }
            Ok(())
        })
        .unwrap();
        assert!(!stale_call);
    }

    #[test]
    fn compactor_preserves_extension_digests_for_multi_property_nodes() {
        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");

        let node = Node::new(NodeType::Function, "worker")
            .with_file_path("worker.rs")
            .with_property("cyclomatic".into(), "3".into())
            .with_property("cognitive".into(), "2".into())
            .with_property("loc".into(), "80".into())
            .with_property("nesting_depth".into(), "1".into());

        write_columnar_from_nodes_edges(vec![node], vec![], &base_path).unwrap();

        let file = File::open(&base_path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let base = ColumnarGraphMmap::open(mmap).unwrap();
        let base_digest = crate::stable_key::node_row_ref(&base, 0)
            .unwrap()
            .extension_digest;

        let out = tmp.path().join("compacted.bin");
        let scratch = tmp.path().join("scratch");
        let stats = GraphCompactor::new(&base, DeltaSegment::default())
            .compact_to_path(&out, &scratch)
            .unwrap();
        assert_eq!(stats.nodes_kept, 1);
        assert_eq!(stats.nodes_dropped, 0);
        assert_eq!(stats.nodes_from_delta, 0);

        let out_file = File::open(&out).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let out_mmap = Arc::new(unsafe { Mmap::map(&out_file).unwrap() });
        let compacted = ColumnarGraphMmap::open(out_mmap).unwrap();
        let compacted_digest = crate::stable_key::node_row_ref(&compacted, 0)
            .unwrap()
            .extension_digest;
        assert_eq!(
            base_digest, compacted_digest,
            "Compacted node must preserve exact extension_digest"
        );
    }

    /// Compaction merges base + delta edges; a pad-less duplicate (e.g. a base edge
    /// written before `call_site_line` was spilled) must not shadow a delta edge's line,
    /// and the survivor must not depend on input order.
    #[test]
    fn dedupe_sorted_edges_keeps_earliest_line_in_any_order() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let pad = |line: u16| {
            let mut p = [0u8; 7];
            p[5..7].copy_from_slice(&line.to_le_bytes());
            p
        };
        let input = vec![
            (a, b, 1u8, [0u8; 7]),
            (a, b, 1u8, pad(256)),
            (a, b, 1u8, pad(42)),
            (a, b, 2u8, [0u8; 7]),
        ];
        let mut fwd = input.clone();
        let mut rev: Vec<_> = input.into_iter().rev().collect();
        dedupe_sorted_edges(&mut fwd);
        dedupe_sorted_edges(&mut rev);
        assert_eq!(fwd, rev);
        // 42 < 256 numerically even though 256's LE pad sorts first byte-wise.
        assert_eq!(fwd, vec![(a, b, 1u8, pad(42)), (a, b, 2u8, [0u8; 7])]);
    }
}
