//! Append-only disk spill for extract → columnar compile without full `Vec` residency.
//!
//! Record layout (little-endian):
//! - **nodes.seg**: `id[16]` + `len[u64]` + `bincode(Node)`
//! - **edges.seg**: `from[16]` + `to[16]` + `edge_type[u8]` + `pad[7]` + `len[u64]` + `bincode(Edge)`
//!
//! The edge blob is always the topology-only canonical edge
//! ([`Edge::for_columnar_digest`]), so compile hashes it as-is for digest identity.
//! Edge metadata travels in the key's `pad[7]` slot — the same 7-byte columnar pad
//! the snapshot stores (`cochange_count`, `jaccard`, `cross_repo`, `call_site_line`
//! clamped to `u16::MAX`); see [`call_site_line_pad`]. Because the pad is part of the
//! 40-byte sort key, duplicate `(from, to, edge_type)` records sort deterministically,
//! and compile folds each group's pads with an order-independent field-wise merge
//! (earliest non-zero `call_site_line`; see [`merge_edge_pads`]).
//!
//! Compile externally sorts by the same keys as [`crate::write_columnar_from_nodes_edges`].

use crate::columnar_snapshot::{
    StringPool, append_node_columnar_prehashed, edge_from_parts, encode_edge_pad,
    encode_node_extension, merge_duplicate_edge_pad, write_columnar_assembled_csr,
};
use crate::csr::{CodeGraphCsr, edge_type_to_u8};
use crate::schema::{Edge, EdgeType, Node, NodeType};
use rayon::prelude::*;
use rgctl_error::{Error, Result};
use rustc_hash::FxHashMap;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::thread;
use uuid::Uuid;

/// Default run size for external merge-sort (~256 MiB of record payload).
///
/// Larger runs cut multi-way merge I/O on kernel-scale spills (nodes/edges
/// segs are hundreds of MiB). Peak RSS during sort grows by one run buffer.
pub const DEFAULT_SORT_RUN_BYTES: usize = 256 * 1024 * 1024;

/// Process-wide sort-run override (`0` = use [`DEFAULT_SORT_RUN_BYTES`]).
/// Set by discover `--with-limits` for constrained containers; leave unset on desktop.
static SORT_RUN_BYTES_OVERRIDE: AtomicUsize = AtomicUsize::new(0);

/// Cap external-sort run buffers for this process (discover `--with-limits`).
pub fn set_sort_run_bytes_override(bytes: Option<usize>) {
    SORT_RUN_BYTES_OVERRIDE.store(bytes.unwrap_or(0), AtomicOrdering::Relaxed);
}

/// Whether constrained-memory sort-run limits are active (`--with-limits`).
pub fn has_sort_run_bytes_override() -> bool {
    SORT_RUN_BYTES_OVERRIDE.load(AtomicOrdering::Relaxed) != 0
}

fn effective_sort_run_bytes() -> usize {
    let o = SORT_RUN_BYTES_OVERRIDE.load(AtomicOrdering::Relaxed);
    if o == 0 { DEFAULT_SORT_RUN_BYTES } else { o }
}

const NODE_KEY_LEN: usize = 16;
const EDGE_KEY_LEN: usize = 16 + 16 + 8; // from + to + type/pad
/// `from[16] + to[16] + edge_type[1]`: the edge identity. Bytes past this are the pad.
const EDGE_IDENTITY_LEN: usize = 16 + 16 + 1;

/// Columnar edge pad carrying only a call-site line (`pad[5..7]`, little-endian
/// `u16`, clamped to `u16::MAX`).
///
/// Lets a spilling builder attach `call_site_line` via
/// [`SegmentedSpill::append_edge_with_pad`] without allocating
/// `Edge::properties`. Byte-identical to what [`encode_edge_pad`] produces for an
/// edge whose only property is `call_site_line`. Line `0` yields an all-zero pad
/// (no line), matching how the snapshot decodes a zero line.
pub fn call_site_line_pad(line: usize) -> [u8; 7] {
    let line = line.min(usize::from(u16::MAX)) as u16;
    let mut pad = [0u8; 7];
    pad[5..7].copy_from_slice(&line.to_le_bytes());
    pad
}

/// Columnar edge pad carrying a normalized `DependsOn` scope bitmask in `pad[4]` high nibble.
pub fn dep_scope_pad(scope: &str) -> [u8; 7] {
    let mut pad = [0u8; 7];
    pad[4] = crate::columnar_snapshot::dep_scope_bits_from_str(scope);
    pad
}

/// Columnar 7-byte pad for `edge`'s properties (what the snapshot stores).
pub fn encode_edge_pad_of(edge: &Edge) -> [u8; 7] {
    encode_edge_pad(edge)
}

/// Merge two columnar pads for the same `(from, to, edge_type)` field by field
/// (earliest non-zero `call_site_line`, `cross_repo` if either, larger co-change
/// pair). Commutative and associative, so the result is order-independent.
pub fn merge_edge_pads(mut a: [u8; 7], b: [u8; 7]) -> [u8; 7] {
    merge_duplicate_edge_pad(&mut a, b);
    a
}

fn edge_pad_from_key(key: &[u8; MAX_SPILL_KEY_LEN]) -> [u8; 7] {
    let mut pad = [0u8; 7];
    pad.copy_from_slice(&key[EDGE_IDENTITY_LEN..EDGE_KEY_LEN]);
    pad
}
/// Cap for one spilled bincode blob. Larger length prefixes are treated as corrupt
/// (ASCII hex / uninitialized bytes interpreted as `u64`).
const MAX_SPILL_BLOB_BYTES: u64 = 32 * 1024 * 1024;

/// Append-only spill writers for nodes and edges during extract.
pub struct SegmentedSpill {
    dir: PathBuf,
    nodes: BufWriter<File>,
    edges: BufWriter<File>,
    node_count: usize,
    edge_count: usize,
    /// Reused bincode buffer (avoids a fresh `Vec<u8>` per append).
    scratch: Vec<u8>,
}

/// Closed spill ready for external sort + columnar compile.
pub struct FinishedSpill {
    dir: PathBuf,
    node_count: usize,
    edge_count: usize,
}

impl SegmentedSpill {
    /// Create spill files under `dir` (created if missing).
    pub fn create(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let nodes = BufWriter::with_capacity(8 * 1024 * 1024, File::create(dir.join("nodes.seg"))?);
        let edges = BufWriter::with_capacity(8 * 1024 * 1024, File::create(dir.join("edges.seg"))?);
        Ok(Self {
            dir,
            nodes,
            edges,
            node_count: 0,
            edge_count: 0,
            scratch: Vec::with_capacity(64 * 1024),
        })
    }

    /// Spill directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Nodes appended so far.
    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// Edges appended so far.
    pub fn edge_count(&self) -> usize {
        self.edge_count
    }

    /// Append a node as length-prefixed bincode with UUID key prefix.
    pub fn append_node(&mut self, node: &Node) -> Result<()> {
        self.scratch.clear();
        bincode::serialize_into(&mut self.scratch, node)
            .map_err(|e| Error::SerdeError(format!("segmented spill node serialize: {e}")))?;
        self.nodes.write_all(node.id.as_bytes())?;
        self.nodes
            .write_all(&(self.scratch.len() as u64).to_le_bytes())?;
        self.nodes.write_all(&self.scratch)?;
        self.node_count += 1;
        Ok(())
    }

    /// Append a pre-serialized node blob (bytes MUST match `bincode::serialize(node)`).
    pub fn append_node_preencoded(&mut self, id: Uuid, encoded_node: &[u8]) -> Result<()> {
        self.nodes.write_all(id.as_bytes())?;
        self.nodes
            .write_all(&(encoded_node.len() as u64).to_le_bytes())?;
        self.nodes.write_all(encoded_node)?;
        self.node_count += 1;
        Ok(())
    }

    /// Append an edge as length-prefixed bincode with sort key prefix.
    ///
    /// The blob is the topology-only canonical edge ([`Edge::for_columnar_digest`]);
    /// the edge's properties survive only as the 7-byte columnar pad
    /// ([`encode_edge_pad`]: `cochange_count`, `jaccard`, `cross_repo`,
    /// `call_site_line` clamped to `u16::MAX`) stored in the key. Properties the
    /// snapshot has no column for are not preserved, exactly as on the
    /// non-spilled path.
    pub fn append_edge(&mut self, edge: &Edge) -> Result<()> {
        self.append_edge_with_pad(edge.from, edge.to, edge.edge_type, encode_edge_pad(edge))
    }

    /// Append an edge from its parts plus a precomputed columnar pad.
    ///
    /// Allocation-free (reuses the spill scratch buffer and never builds
    /// `Edge::properties`), so a spilling builder can carry metadata such as
    /// `call_site_line` (see [`call_site_line_pad`]) without per-edge heap work.
    pub fn append_edge_with_pad(
        &mut self,
        from: Uuid,
        to: Uuid,
        edge_type: EdgeType,
        pad: [u8; 7],
    ) -> Result<()> {
        self.scratch.clear();
        bincode::serialize_into(&mut self.scratch, &Edge::new(from, to, edge_type))
            .map_err(|e| Error::SerdeError(format!("segmented spill edge serialize: {e}")))?;
        let mut key = [0u8; EDGE_KEY_LEN];
        key[..16].copy_from_slice(from.as_bytes());
        key[16..32].copy_from_slice(to.as_bytes());
        key[32] = edge_type_to_u8(edge_type);
        key[EDGE_IDENTITY_LEN..EDGE_KEY_LEN].copy_from_slice(&pad);
        self.edges.write_all(&key)?;
        self.edges
            .write_all(&(self.scratch.len() as u64).to_le_bytes())?;
        self.edges.write_all(&self.scratch)?;
        self.edge_count += 1;
        Ok(())
    }

    /// Flush and close writers.
    pub fn finish(mut self) -> Result<FinishedSpill> {
        self.nodes.flush()?;
        self.edges.flush()?;
        // Drop writers so files are closed before sort reopens them.
        drop(self.nodes);
        drop(self.edges);
        Ok(FinishedSpill {
            dir: self.dir,
            node_count: self.node_count,
            edge_count: self.edge_count,
        })
    }
}

impl FinishedSpill {
    /// Spill directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Nodes appended so far.
    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// Edges appended so far.
    pub fn edge_count(&self) -> usize {
        self.edge_count
    }

    /// Remove the spill directory tree.
    pub fn cleanup(self) -> Result<()> {
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
        }
        Ok(())
    }
}

/// Read externally-sorted nodes and edges from a finished spill (for delta compact).
pub fn materialize_sorted_graph(spill: &FinishedSpill) -> Result<(Vec<Node>, Vec<Edge>)> {
    let dir = &spill.dir;
    let nodes_unsorted = dir.join("nodes.seg");
    let edges_unsorted = dir.join("edges.seg");
    let nodes_sorted = dir.join("nodes.sorted.seg");
    let edges_sorted = dir.join("edges.sorted.seg");

    thread::scope(|scope| -> Result<()> {
        let node_err = scope.spawn(|| {
            external_sort_records(
                &nodes_unsorted,
                &nodes_sorted,
                NODE_KEY_LEN,
                effective_sort_run_bytes(),
                spill.node_count,
            )
        });
        let edge_err = scope.spawn(|| {
            external_sort_records(
                &edges_unsorted,
                &edges_sorted,
                EDGE_KEY_LEN,
                effective_sort_run_bytes(),
                spill.edge_count,
            )
        });
        node_err
            .join()
            .map_err(|_| Error::GraphError("node sort panicked".into()))??;
        edge_err
            .join()
            .map_err(|_| Error::GraphError("edge sort panicked".into()))??;
        Ok(())
    })?;

    let mut nodes = Vec::with_capacity(spill.node_count);
    {
        let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(&nodes_sorted)?);
        for i in 0..spill.node_count {
            let rec = read_one_record_at(&mut reader, NODE_KEY_LEN, "node", i, spill.node_count)?;
            let node: Node = bincode::deserialize(&rec.blob)
                .map_err(|e| Error::SerdeError(format!("segmented spill node deserialize: {e}")))?;
            nodes.push(node);
        }
    }

    let mut edges = Vec::with_capacity(spill.edge_count);
    {
        let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(&edges_sorted)?);
        for i in 0..spill.edge_count {
            let rec = read_one_record_at(&mut reader, EDGE_KEY_LEN, "edge", i, spill.edge_count)?;
            let edge: Edge = bincode::deserialize(&rec.blob)
                .map_err(|e| Error::SerdeError(format!("segmented spill edge deserialize: {e}")))?;
            // The blob is topology-only; restore pad-encoded properties from the key
            // so incremental compaction keeps `call_site_line` & co.
            edges.push(edge_from_parts(
                edge.from,
                edge.to,
                edge.edge_type,
                edge_pad_from_key(&rec.key),
            ));
        }
    }

    Ok((nodes, edges))
}

/// Compile a columnar v2 snapshot from a finished spill (external sort + stream encode).
///
/// Digest matches [`crate::write_columnar_from_nodes_edges`] for the same node/edge set.
/// Removes the spill directory on success.
pub fn write_columnar_from_spill(spill: FinishedSpill, path: &Path) -> Result<String> {
    let dir = spill.dir.clone();
    let node_count = spill.node_count;
    let edge_count = spill.edge_count;

    let nodes_unsorted = dir.join("nodes.seg");
    let edges_unsorted = dir.join("edges.seg");
    let nodes_sorted = dir.join("nodes.sorted.seg");
    let edges_sorted = dir.join("edges.sorted.seg");

    thread::scope(|scope| -> Result<()> {
        let node_err = scope.spawn(|| {
            external_sort_records(
                &nodes_unsorted,
                &nodes_sorted,
                NODE_KEY_LEN,
                effective_sort_run_bytes(),
                node_count,
            )
        });
        let edge_err = scope.spawn(|| {
            external_sort_records(
                &edges_unsorted,
                &edges_sorted,
                EDGE_KEY_LEN,
                effective_sort_run_bytes(),
                edge_count,
            )
        });
        node_err
            .join()
            .map_err(|_| Error::GraphError("node sort panicked".into()))??;
        edge_err
            .join()
            .map_err(|_| Error::GraphError("edge sort panicked".into()))??;
        Ok(())
    })?;

    let mut hasher = blake3::Hasher::new();
    let mut strings = StringPool::new();
    let mut node_rows = Vec::with_capacity(node_count);
    let mut extensions_blob = Vec::new();
    let mut name_index: FxHashMap<String, Vec<Uuid>> =
        FxHashMap::with_capacity_and_hasher(node_count / 2, Default::default());
    let mut type_index: HashMap<NodeType, Vec<Uuid>> = HashMap::new();

    {
        const NODE_CHUNK_SIZE: usize = 4_096;
        let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(&nodes_sorted)?);
        let mut prev_key: Option<[u8; MAX_SPILL_KEY_LEN]> = None;
        let mut prev_key_len = 0usize;
        let mut chunk_arena: Vec<u8> = Vec::with_capacity(2 * 1024 * 1024);
        let mut chunk_ranges: Vec<(usize, usize)> = Vec::with_capacity(NODE_CHUNK_SIZE);
        let mut key_buf = [0u8; MAX_SPILL_KEY_LEN];

        let flush_node_chunk = |chunk_arena: &mut Vec<u8>,
                                chunk_ranges: &mut Vec<(usize, usize)>,
                                hasher: &mut blake3::Hasher,
                                strings: &mut StringPool,
                                extensions_blob: &mut Vec<u8>,
                                name_index: &mut FxHashMap<String, Vec<Uuid>>,
                                type_index: &mut HashMap<NodeType, Vec<Uuid>>,
                                node_rows: &mut Vec<crate::columnar_snapshot::NodeRow>|
         -> Result<()> {
            if chunk_ranges.is_empty() {
                return Ok(());
            }
            let arena_slice = chunk_arena.as_slice();
            let decoded: Vec<(Node, Vec<u8>)> = if chunk_ranges.len() >= 128 {
                chunk_ranges
                    .par_iter()
                    .map(|&(start, end)| {
                        let blob = &arena_slice[start..end];
                        let node: Node = bincode::deserialize(blob).map_err(|e| {
                            Error::SerdeError(format!("segmented spill node deserialize: {e}"))
                        })?;
                        let ext = encode_node_extension(&node)?;
                        Ok((node, ext))
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                chunk_ranges
                    .iter()
                    .map(|&(start, end)| {
                        let blob = &arena_slice[start..end];
                        let node: Node = bincode::deserialize(blob).map_err(|e| {
                            Error::SerdeError(format!("segmented spill node deserialize: {e}"))
                        })?;
                        let ext = encode_node_extension(&node)?;
                        Ok((node, ext))
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            for ((node, ext), &(start, end)) in decoded.iter().zip(chunk_ranges.iter()) {
                append_node_columnar_prehashed(
                    node,
                    &arena_slice[start..end],
                    hasher,
                    strings,
                    extensions_blob,
                    name_index,
                    type_index,
                    node_rows,
                    Some(ext.as_slice()),
                )?;
            }
            chunk_ranges.clear();
            chunk_arena.clear();
            Ok(())
        };

        for i in 0..node_count {
            let start = chunk_arena.len();
            let read_len = read_record_into_arena_at(
                &mut reader,
                NODE_KEY_LEN,
                &mut key_buf,
                &mut chunk_arena,
                "node",
                i,
                node_count,
            )?;
            if prev_key
                .as_ref()
                .is_some_and(|k| k[..prev_key_len] == key_buf[..NODE_KEY_LEN])
            {
                chunk_arena.truncate(start);
                continue;
            }
            prev_key = Some(key_buf);
            prev_key_len = NODE_KEY_LEN;
            chunk_ranges.push((start, start + read_len));
            if chunk_ranges.len() >= NODE_CHUNK_SIZE {
                flush_node_chunk(
                    &mut chunk_arena,
                    &mut chunk_ranges,
                    &mut hasher,
                    &mut strings,
                    &mut extensions_blob,
                    &mut name_index,
                    &mut type_index,
                    &mut node_rows,
                )?;
            }
        }
        flush_node_chunk(
            &mut chunk_arena,
            &mut chunk_ranges,
            &mut hasher,
            &mut strings,
            &mut extensions_blob,
            &mut name_index,
            &mut type_index,
            &mut node_rows,
        )?;
    }

    let mut node_id_to_row: FxHashMap<[u8; 16], u32> =
        FxHashMap::with_capacity_and_hasher(node_rows.len(), Default::default());
    for (idx, row) in node_rows.iter().enumerate() {
        node_id_to_row.insert(row.id, idx as u32);
    }

    let mut indexed_edges: Vec<(u32, u32, u8, [u8; 7])> = Vec::with_capacity(edge_count);
    {
        let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(&edges_sorted)?);
        // Identity of the current `(from, to, edge_type)` group, and whether its
        // first record was emitted (it is skipped when an endpoint is dangling, in
        // which case later duplicates must not touch an unrelated `last` row).
        let mut group: Option<[u8; EDGE_IDENTITY_LEN]> = None;
        let mut group_emitted = false;
        let mut cached_from: Option<([u8; 16], u32)> = None;
        let mut key_buf = [0u8; MAX_SPILL_KEY_LEN];
        let mut edge_blob: Vec<u8> = Vec::with_capacity(256);
        for i in 0..edge_count {
            edge_blob.clear();
            read_record_into_arena_at(
                &mut reader,
                EDGE_KEY_LEN,
                &mut key_buf,
                &mut edge_blob,
                "edge",
                i,
                edge_count,
            )?;
            let pad = edge_pad_from_key(&key_buf);
            if group
                .as_ref()
                .is_some_and(|g| g[..] == key_buf[..EDGE_IDENTITY_LEN])
            {
                // Field-wise, order-independent merge of the duplicate's pad.
                if group_emitted && let Some(last) = indexed_edges.last_mut() {
                    merge_duplicate_edge_pad(&mut last.3, pad);
                }
                continue;
            }
            let mut identity = [0u8; EDGE_IDENTITY_LEN];
            identity.copy_from_slice(&key_buf[..EDGE_IDENTITY_LEN]);
            group = Some(identity);
            group_emitted = false;
            let mut from_bytes = [0u8; 16];
            from_bytes.copy_from_slice(&key_buf[..16]);
            let mut to_bytes = [0u8; 16];
            to_bytes.copy_from_slice(&key_buf[16..32]);
            let src = match cached_from {
                Some((prev, idx)) if prev == from_bytes => idx,
                _ => {
                    let Some(&idx) = node_id_to_row.get(&from_bytes) else {
                        continue;
                    };
                    cached_from = Some((from_bytes, idx));
                    idx
                }
            };
            let Some(&dst) = node_id_to_row.get(&to_bytes) else {
                continue;
            };
            // The blob is already the canonical digest bytes; the pad rides in the key.
            hasher.update(&edge_blob);
            indexed_edges.push((src, dst, key_buf[32], pad));
            group_emitted = true;
        }
    }
    drop(node_id_to_row);

    let content_digest = hasher.finalize().to_hex().to_string();
    let (csr, sparse_pads) =
        CodeGraphCsr::from_indexed_edges_with_pads(node_rows.len(), &indexed_edges);
    drop(indexed_edges);
    write_columnar_assembled_csr(
        path,
        &node_rows,
        &csr,
        &sparse_pads,
        &strings,
        &extensions_blob,
        &name_index,
        &type_index,
        &content_digest,
    )?;

    spill.cleanup()?;
    Ok(content_digest)
}

#[derive(Clone, Copy)]
struct ArenaEntry {
    key: [u8; MAX_SPILL_KEY_LEN],
    key_len: u8,
    offset: u64,
    len: u32,
}

fn external_sort_records(
    input: &Path,
    output: &Path,
    key_len: usize,
    run_bytes: usize,
    record_count: usize,
) -> Result<()> {
    if record_count == 0 {
        File::create(output)?;
        return Ok(());
    }

    let meta = fs::metadata(input)?;
    // Small enough to sort in one pass in RAM (contiguous arena — zero per-record Vec allocs).
    if meta.len() as usize <= run_bytes || record_count < 10_000 {
        let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(input)?);
        let mut arena = Vec::with_capacity(meta.len() as usize);
        let mut entries = Vec::with_capacity(record_count);
        let mut key_buf = [0u8; MAX_SPILL_KEY_LEN];
        for _ in 0..record_count {
            let offset = arena.len() as u64;
            let len = read_record_into_arena(&mut reader, key_len, &mut key_buf, &mut arena)?;
            entries.push(ArenaEntry {
                key: key_buf,
                key_len: key_len as u8,
                offset,
                len: len as u32,
            });
        }
        entries.par_sort_unstable_by(|a, b| {
            a.key[..a.key_len as usize].cmp(&b.key[..b.key_len as usize])
        });
        write_arena_records(output, &entries, &arena)?;
        return Ok(());
    }

    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    let run_prefix = output.file_stem().and_then(|s| s.to_str()).unwrap_or("run");
    let mut run_paths = Vec::new();
    let mut reader = BufReader::with_capacity(8 * 1024 * 1024, File::open(input)?);
    let mut remaining = record_count;
    let mut run_idx = 0usize;
    let mut arena = Vec::with_capacity(run_bytes.min(64 * 1024 * 1024));
    let mut entries = Vec::new();
    let mut key_buf = [0u8; MAX_SPILL_KEY_LEN];

    while remaining > 0 {
        arena.clear();
        entries.clear();
        let mut batch_bytes = 0usize;
        while remaining > 0 && (entries.is_empty() || batch_bytes < run_bytes) {
            let offset = arena.len() as u64;
            let len = read_record_into_arena(&mut reader, key_len, &mut key_buf, &mut arena)?;
            batch_bytes += key_len + 8 + len;
            entries.push(ArenaEntry {
                key: key_buf,
                key_len: key_len as u8,
                offset,
                len: len as u32,
            });
            remaining -= 1;
        }
        entries.par_sort_unstable_by(|a, b| {
            a.key[..a.key_len as usize].cmp(&b.key[..b.key_len as usize])
        });
        let run_path = parent.join(format!("{run_prefix}-{run_idx}.seg"));
        write_arena_records(&run_path, &entries, &arena)?;
        run_paths.push(run_path);
        run_idx += 1;
    }
    drop(entries);
    drop(arena);

    if run_paths.len() == 1 {
        fs::rename(&run_paths[0], output)?;
        return Ok(());
    }

    k_way_merge(&run_paths, output, key_len)?;
    for p in run_paths {
        let _ = fs::remove_file(p);
    }
    Ok(())
}

const MAX_SPILL_KEY_LEN: usize = EDGE_KEY_LEN;

#[derive(Debug)]
struct SpillRecord {
    key: [u8; MAX_SPILL_KEY_LEN],
    key_len: usize,
    blob: Vec<u8>,
}

fn read_one_record_at<R: Read>(
    reader: &mut R,
    key_len: usize,
    kind: &str,
    index: usize,
    total: usize,
) -> Result<SpillRecord> {
    read_record_or_eof(reader, key_len)?.ok_or_else(|| {
        Error::IoError(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            format!("spill {kind} truncated at {index}/{total}"),
        ))
    })
}

/// Read one length-prefixed record, appending its payload directly into `arena`.
/// Returns `Ok(None)` only at a clean record boundary.
fn read_record_into_arena_or_eof<R: Read>(
    reader: &mut R,
    key_len: usize,
    key_out: &mut [u8; MAX_SPILL_KEY_LEN],
    arena: &mut Vec<u8>,
) -> Result<Option<usize>> {
    let mut got = 0usize;
    while got < key_len {
        let n = reader.read(&mut key_out[got..key_len])?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            return Err(Error::IoError(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                format!("spill record truncated after {got}/{key_len} key bytes"),
            )));
        }
        got += n;
    }

    let mut len_buf = [0u8; 8];
    reader.read_exact(&mut len_buf).map_err(|e| {
        if e.kind() == ErrorKind::UnexpectedEof {
            Error::IoError(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "spill record truncated at length prefix",
            ))
        } else {
            Error::IoError(e)
        }
    })?;
    let len_u64 = u64::from_le_bytes(len_buf);
    if len_u64 > MAX_SPILL_BLOB_BYTES {
        return Err(Error::SerdeError(format!(
            "spill record length {len_u64} exceeds {MAX_SPILL_BLOB_BYTES} (corrupt length prefix)"
        )));
    }
    let len = len_u64 as usize;
    let start = arena.len();
    arena.try_reserve(len).map_err(|_| {
        Error::SerdeError(format!("spill record length {len} too large to allocate"))
    })?;
    arena.resize(start + len, 0);
    reader
        .read_exact(&mut arena[start..start + len])
        .map_err(|e| {
            arena.truncate(start);
            if e.kind() == ErrorKind::UnexpectedEof {
                Error::IoError(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    format!("spill record truncated: expected {len} blob bytes"),
                ))
            } else {
                Error::IoError(e)
            }
        })?;
    Ok(Some(len))
}

fn read_record_into_arena<R: Read>(
    reader: &mut R,
    key_len: usize,
    key_out: &mut [u8; MAX_SPILL_KEY_LEN],
    arena: &mut Vec<u8>,
) -> Result<usize> {
    read_record_into_arena_or_eof(reader, key_len, key_out, arena)?.ok_or_else(|| {
        Error::IoError(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            "spill: unexpected end of records",
        ))
    })
}

fn read_record_into_arena_at<R: Read>(
    reader: &mut R,
    key_len: usize,
    key_out: &mut [u8; MAX_SPILL_KEY_LEN],
    arena: &mut Vec<u8>,
    kind: &str,
    index: usize,
    total: usize,
) -> Result<usize> {
    read_record_into_arena_or_eof(reader, key_len, key_out, arena)?.ok_or_else(|| {
        Error::IoError(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            format!("spill {kind} truncated at {index}/{total}"),
        ))
    })
}

/// Read one length-prefixed spill record. `Ok(None)` only at a clean record boundary.
fn read_record_or_eof<R: Read>(reader: &mut R, key_len: usize) -> Result<Option<SpillRecord>> {
    let mut key = [0u8; MAX_SPILL_KEY_LEN];
    let mut blob = Vec::new();
    match read_record_into_arena_or_eof(reader, key_len, &mut key, &mut blob)? {
        Some(_) => Ok(Some(SpillRecord { key, key_len, blob })),
        None => Ok(None),
    }
}

fn write_arena_records(path: &Path, entries: &[ArenaEntry], arena: &[u8]) -> Result<()> {
    let mut w = BufWriter::with_capacity(8 * 1024 * 1024, File::create(path)?);
    for entry in entries {
        let start = entry.offset as usize;
        let end = start + entry.len as usize;
        w.write_all(&entry.key[..entry.key_len as usize])?;
        w.write_all(&(entry.len as u64).to_le_bytes())?;
        w.write_all(&arena[start..end])?;
    }
    w.flush()?;
    Ok(())
}

#[derive(Eq)]
struct HeapEntry {
    key: [u8; MAX_SPILL_KEY_LEN],
    key_len: usize,
    blob: Vec<u8>,
    run_idx: usize,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.key[..self.key_len] == other.key[..other.key_len] && self.run_idx == other.run_idx
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse for min-heap via BinaryHeap
        match other.key[..other.key_len].cmp(&self.key[..self.key_len]) {
            std::cmp::Ordering::Equal => other.run_idx.cmp(&self.run_idx),
            o => o,
        }
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn k_way_merge(run_paths: &[PathBuf], output: &Path, key_len: usize) -> Result<()> {
    let mut readers: Vec<BufReader<File>> = run_paths
        .iter()
        .map(|p| Ok(BufReader::with_capacity(1024 * 1024, File::open(p)?)))
        .collect::<Result<Vec<_>>>()?;

    let mut heap = BinaryHeap::new();
    for (i, reader) in readers.iter_mut().enumerate() {
        if let Some(rec) = read_record_or_eof(reader, key_len)? {
            heap.push(HeapEntry {
                key: rec.key,
                key_len: rec.key_len,
                blob: rec.blob,
                run_idx: i,
            })
        }
    }

    let mut out = BufWriter::with_capacity(8 * 1024 * 1024, File::create(output)?);
    while let Some(mut entry) = heap.pop() {
        out.write_all(&entry.key[..entry.key_len])?;
        out.write_all(&(entry.blob.len() as u64).to_le_bytes())?;
        out.write_all(&entry.blob)?;
        let i = entry.run_idx;
        entry.blob.clear();
        if read_record_into_arena_or_eof(&mut readers[i], key_len, &mut entry.key, &mut entry.blob)?
            .is_some()
        {
            entry.key_len = key_len;
            heap.push(entry);
        }
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/segmented_spill_tests.rs"]
mod tests;
