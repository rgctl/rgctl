//! Columnar mmap graph snapshot (format v2).
//!
//! Hot columns (node ids, types, edge topology) are fixed-width in the mmap.
//! Open parses only the header + small index sections — not the full node/edge vectors.
//!
//! **Complexity:** open is O(1) for node columns; UUID lookup is O(log N) binary search on sorted rows;
//! `find_nodes_by_name` uses the embedded name index (lazy-parsed) without hydrating a [`MemoryBackend`].

use crate::backend::MemoryBackend;
use crate::csr::{CodeGraphCsr, edge_type_from_u8, edge_type_to_u8};
use crate::lazy_collections::LazyStringMap;
use crate::normalize_path_str;
use crate::schema::{Edge, EdgeType, GraphParameter, Node, NodeType, SharedStr};
use crate::snapshot::{PreparedGraphSnapshot, PreparedIndexes, SNAPSHOT_MAGIC};
use memmap2::Mmap;
use rgctl_error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Process-wide count of cold [`NodeExtension`] bincode deserializations via
/// [`ColumnarGraphMmap::materialize_node_at`] / [`ColumnarGraphMmap::get_node`].
static COLD_EXT_DESERIALIZATIONS: AtomicUsize = AtomicUsize::new(0);

/// Number of cold `NodeExtension` deserializations since the last reset.
pub fn cold_ext_deserialization_count() -> usize {
    COLD_EXT_DESERIALIZATIONS.load(AtomicOrdering::Relaxed)
}

/// Reset the cold-extension deserialization counter (tests / gates).
pub fn reset_cold_ext_deserialization_count() {
    COLD_EXT_DESERIALIZATIONS.store(0, AtomicOrdering::Relaxed);
}
/// Snapshot file format version for columnar layout.
///
/// - v4 packs 2 visibility bits + declaration bit into `NodeRow.node_type` high bits.
/// - v5 replaces 40-byte UUID `EdgeRow` records with aligned zero-copy bidirectional
///   CSR arrays (`row_ptr`, `in_row_ptr`, `targets`, `in_targets`, `edge_types`,
///   `in_edge_types`) plus a sparse edge-pad table. Older v2–v4 files remain readable.
pub const COLUMNAR_SNAPSHOT_VERSION: u32 = 5;

/// Mask isolating the `NodeType` id from the packed `NodeRow.node_type`.
pub(crate) const NODE_TYPE_MASK: u16 = 0x0FFF;
/// Packed bit: symbol is a bodiless declaration (`callable_role ==
/// "declaration"` — header prototype, interface signature). Lets query
/// paths skip declaration-role symbols without cold `NodeExtension` decodes.
pub(crate) const NODE_DECLARATION_BIT: u16 = 1 << 12;
/// Bit offset of the visibility bits inside `NodeRow.node_type`.
const NODE_VISIBILITY_SHIFT: u16 = 14;

const HEADER_SIZE: usize = 136;
const NODE_ROW_SIZE: usize = 64;
const EDGE_ROW_SIZE: usize = 40;
const SPARSE_EDGE_PAD_SIZE: usize = 12;
const _: () = assert!(std::mem::size_of::<NodeRow>() == NODE_ROW_SIZE);
const _: () = assert!(std::mem::size_of::<EdgeRow>() == EDGE_ROW_SIZE);

#[inline]
const fn align4(n: usize) -> usize {
    (n + 3) & !3
}

#[inline]
const fn align8_u64(n: u64) -> u64 {
    (n + 7) & !7
}

const DECL_LEN_NONE: u32 = u32::MAX;
const OVERFLOW_NONE: (u32, u32) = (u32::MAX, u32::MAX);
const TOKEN_LEN_NONE: u16 = u16::MAX;
const EXTENSION_SPAN_TAIL_BYTES: usize = 4 + 8 + 2;

const fn default_decl_len_none() -> u32 {
    DECL_LEN_NONE
}

const fn default_overflow_none() -> (u32, u32) {
    OVERFLOW_NONE
}

const fn default_token_len_none() -> u16 {
    TOKEN_LEN_NONE
}

/// Per-node cold fields stored as a small bincode blob.
///
/// `properties` uses [`LazyStringMap`], which serializes keys in sorted order so
/// extension blob bytes (and [`crate::stable_key::extension_digest`]) are stable (#93).
///
/// The trailing 14 bytes (`decl_byte_len`, `name_span_overflow`, `name_token_len`) are
/// fixed-width and position-independent (Green: relative to `NodeRow::start_byte`), so:
/// 1. [`extension_digest_excluding_spans`] hashes the raw mmap slice with zero bincode decode/encode.
/// 2. [`ColumnarGraphMmap::materialize_node_hot_at`] reads spans in O(1) from the 14-byte tail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct NodeExtension {
    qualified_name: Option<String>,
    identity_discriminator: Option<String>,
    return_type: Option<String>,
    code_hash: Option<String>,
    #[serde(default)]
    token_bloom: Option<[u64; 4]>,
    parameters: Vec<GraphParameter>,
    properties: LazyStringMap,
    labels: Vec<String>,
    /// Declaration byte length (`end_byte - start_byte`), or [`DECL_LEN_NONE`].
    #[serde(default = "default_decl_len_none")]
    decl_byte_len: u32,
    /// Overflow when identifier starts ≥ 65535 bytes after `start_byte`: `(rel_start, byte_len)`.
    #[serde(default = "default_overflow_none")]
    name_span_overflow: (u32, u32),
    /// Raw identifier token length when it differs from the stored node name length.
    #[serde(default = "default_token_len_none")]
    name_token_len: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct NodeExtensionV2WithSpans {
    qualified_name: Option<String>,
    return_type: Option<String>,
    code_hash: Option<String>,
    #[serde(default)]
    token_bloom: Option<[u64; 4]>,
    parameters: Vec<GraphParameter>,
    properties: LazyStringMap,
    labels: Vec<String>,
    /// Declaration byte length (`end_byte - start_byte`), or [`DECL_LEN_NONE`].
    #[serde(default = "default_decl_len_none")]
    decl_byte_len: u32,
    /// Overflow when identifier starts ≥ 65535 bytes after `start_byte`: `(rel_start, byte_len)`.
    #[serde(default = "default_overflow_none")]
    name_span_overflow: (u32, u32),
    /// Raw identifier token length when it differs from the stored node name length.
    #[serde(default = "default_token_len_none")]
    name_token_len: u16,
}

impl Default for NodeExtension {
    fn default() -> Self {
        Self {
            qualified_name: None,
            identity_discriminator: None,
            return_type: None,
            code_hash: None,
            token_bloom: None,
            parameters: Vec::new(),
            properties: LazyStringMap::new(),
            labels: Vec::new(),
            decl_byte_len: DECL_LEN_NONE,
            name_span_overflow: OVERFLOW_NONE,
            name_token_len: TOKEN_LEN_NONE,
        }
    }
}

impl NodeExtension {
    #[inline]
    fn end_byte_for(&self, start_byte: Option<u32>) -> Option<u32> {
        if self.decl_byte_len == DECL_LEN_NONE {
            None
        } else {
            start_byte?.checked_add(self.decl_byte_len)
        }
    }

    #[inline]
    fn overflow_opt(&self) -> Option<(u32, u32)> {
        (self.name_span_overflow != OVERFLOW_NONE).then_some(self.name_span_overflow)
    }

    #[inline]
    fn token_len_opt(&self) -> Option<u16> {
        (self.name_token_len != TOKEN_LEN_NONE).then_some(self.name_token_len)
    }
}

/// Decode the fixed 14-byte Green span tail from a current-format `NodeExtension` blob
/// without deserializing strings/maps.
#[inline]
fn decode_extension_span_tail(
    ext_bytes: Option<&[u8]>,
    start_byte: Option<u32>,
) -> (Option<u32>, Option<(u32, u32)>, Option<u16>) {
    let Some(start) = start_byte else {
        return (None, None, None);
    };
    let Some(bytes) = ext_bytes else {
        return (None, None, None);
    };
    if bytes.len() < EXTENSION_SPAN_TAIL_BYTES {
        return (None, None, None);
    }
    let tail = &bytes[bytes.len() - EXTENSION_SPAN_TAIL_BYTES..];
    let decl_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    let ov_start = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
    let ov_len = u32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
    let tok_len = u16::from_le_bytes([tail[12], tail[13]]);

    let end_byte = (decl_len != DECL_LEN_NONE).then(|| start.saturating_add(decl_len));
    let overflow = ((ov_start, ov_len) != OVERFLOW_NONE).then_some((ov_start, ov_len));
    let token_len = (tok_len != TOKEN_LEN_NONE).then_some(tok_len);
    (end_byte, overflow, token_len)
}

/// Borrowed view for write-path serialization (no String/Vec clones).
#[derive(Serialize)]
struct NodeExtensionRef<'a> {
    qualified_name: Option<&'a str>,
    identity_discriminator: Option<&'a str>,
    return_type: Option<&'a str>,
    code_hash: Option<&'a str>,
    token_bloom: Option<[u64; 4]>,
    parameters: &'a [GraphParameter],
    properties: &'a LazyStringMap,
    labels: &'a [String],
    /// Fixed 14-byte Green span tail so bincode layout matches [`NodeExtension`].
    decl_byte_len: u32,
    name_span_overflow: (u32, u32),
    name_token_len: u16,
}

impl NodeExtensionRef<'_> {
    fn from_node(node: &Node) -> NodeExtensionRef<'_> {
        let decl_byte_len = match (node.start_byte, node.end_byte) {
            (Some(s), Some(e)) if e >= s => e - s,
            _ => DECL_LEN_NONE,
        };
        NodeExtensionRef {
            qualified_name: node.qualified_name.as_deref(),
            identity_discriminator: node.identity_discriminator(),
            return_type: node.return_type.as_deref(),
            code_hash: node.code_hash.as_deref(),
            token_bloom: node.token_bloom,
            parameters: &node.parameters,
            properties: &node.properties,
            labels: &node.labels,
            decl_byte_len,
            name_span_overflow: node.name_span_overflow.unwrap_or(OVERFLOW_NONE),
            name_token_len: node.name_token_len.unwrap_or(TOKEN_LEN_NONE),
        }
    }
}

/// Pre-`token_bloom` extension layout for columnar snapshot backward compatibility.
#[derive(Debug, Clone, Deserialize)]
struct NodeExtensionV1 {
    qualified_name: Option<String>,
    return_type: Option<String>,
    code_hash: Option<String>,
    parameters: Vec<GraphParameter>,
    properties: LazyStringMap,
    labels: Vec<String>,
}

/// Pre-span-fields layout (`token_bloom` present, no Red-Green spans).
#[derive(Debug, Clone, Deserialize)]
struct NodeExtensionV2 {
    qualified_name: Option<String>,
    return_type: Option<String>,
    code_hash: Option<String>,
    #[serde(default)]
    token_bloom: Option<[u64; 4]>,
    parameters: Vec<GraphParameter>,
    properties: LazyStringMap,
    labels: Vec<String>,
}

fn decode_node_extension(bytes: &[u8], version: u32) -> Result<NodeExtension> {
    if version >= 3 {
        return bincode::deserialize(bytes)
            .map_err(|err| Error::SerdeError(format!("node extension: {err}")));
    }
    if let Ok(ext) = bincode::deserialize::<NodeExtensionV2WithSpans>(bytes) {
        return Ok(NodeExtension {
            qualified_name: ext.qualified_name,
            identity_discriminator: None,
            return_type: ext.return_type,
            code_hash: ext.code_hash,
            token_bloom: ext.token_bloom,
            parameters: ext.parameters,
            properties: ext.properties,
            labels: ext.labels,
            decl_byte_len: ext.decl_byte_len,
            name_span_overflow: ext.name_span_overflow,
            name_token_len: ext.name_token_len,
        });
    }
    if let Ok(v2) = bincode::deserialize::<NodeExtensionV2>(bytes) {
        return Ok(NodeExtension {
            qualified_name: v2.qualified_name,
            identity_discriminator: None,
            return_type: v2.return_type,
            code_hash: v2.code_hash,
            token_bloom: v2.token_bloom,
            parameters: v2.parameters,
            properties: v2.properties,
            labels: v2.labels,
            decl_byte_len: DECL_LEN_NONE,
            name_span_overflow: OVERFLOW_NONE,
            name_token_len: TOKEN_LEN_NONE,
        });
    }
    let legacy = bincode::deserialize::<NodeExtensionV1>(bytes)
        .map_err(|err| Error::SerdeError(format!("node extension: {err}")))?;
    Ok(NodeExtension {
        qualified_name: legacy.qualified_name,
        identity_discriminator: None,
        return_type: legacy.return_type,
        code_hash: legacy.code_hash,
        token_bloom: None,
        parameters: legacy.parameters,
        properties: legacy.properties,
        labels: legacy.labels,
        decl_byte_len: DECL_LEN_NONE,
        name_span_overflow: OVERFLOW_NONE,
        name_token_len: TOKEN_LEN_NONE,
    })
}

/// Zero-copy BLAKE3-8 digest of a node extension blob.
///
/// Because [`NodeExtension`] encodes only relative (Green) span lengths (`decl_byte_len`,
/// `name_span_overflow`, `name_token_len`), line or byte shifts above a symbol do not alter
/// the extension blob bytes, so hashing the raw mmap slice is both zero-allocation and shift-invariant.
pub(crate) fn extension_digest_excluding_spans(bytes: Option<&[u8]>) -> u64 {
    match bytes {
        None | Some([]) => 0,
        Some(blob) => {
            let hash = blake3::hash(blob);
            u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8 bytes"))
        }
    }
}

fn borrowed_optional_string<'a>(bytes: &'a [u8], offset: &mut usize) -> Result<Option<&'a str>> {
    let malformed = || Error::SerdeError("node extension string out of range".into());
    let tag = *bytes.get(*offset).ok_or_else(malformed)?;
    *offset += 1;
    if tag == 0 {
        return Ok(None);
    }
    if tag != 1 {
        return Err(malformed());
    }
    let end = offset.checked_add(8).ok_or_else(malformed)?;
    let length = u64::from_le_bytes(
        bytes
            .get(*offset..end)
            .ok_or_else(malformed)?
            .try_into()
            .map_err(|_| malformed())?,
    );
    let length = usize::try_from(length).map_err(|_| malformed())?;
    *offset = end;
    let end = offset.checked_add(length).ok_or_else(malformed)?;
    let text = std::str::from_utf8(bytes.get(*offset..end).ok_or_else(malformed)?)
        .map_err(|_| malformed())?;
    *offset = end;
    Ok(Some(text))
}

struct V3ExtensionSlices<'a> {
    qn: &'a [u8],
    ret: &'a [u8],
    ch_bloom: &'a [u8],
    params: &'a [u8],
    props_and_labels: &'a [u8],
}

#[inline]
fn skip_bincode_str(bytes: &[u8], offset: &mut usize, limit: usize) -> Option<()> {
    let len_end = offset.checked_add(8)?;
    if len_end > limit {
        return None;
    }
    let len = usize::try_from(u64::from_le_bytes(
        bytes.get(*offset..len_end)?.try_into().ok()?,
    ))
    .ok()?;
    let str_end = len_end.checked_add(len)?;
    if str_end > limit {
        return None;
    }
    *offset = str_end;
    Some(())
}

#[inline]
fn skip_bincode_opt_str(bytes: &[u8], offset: &mut usize, limit: usize) -> Option<()> {
    if *offset >= limit {
        return None;
    }
    let tag = *bytes.get(*offset)?;
    *offset += 1;
    match tag {
        0 => Some(()),
        1 => skip_bincode_str(bytes, offset, limit),
        _ => None,
    }
}

#[inline]
fn split_v3_extension_slices(bytes: &[u8]) -> Option<V3ExtensionSlices<'_>> {
    if bytes.len() < EXTENSION_SPAN_TAIL_BYTES {
        return None;
    }
    let body_end = bytes.len() - EXTENSION_SPAN_TAIL_BYTES;
    let mut off = 0usize;

    skip_bincode_opt_str(bytes, &mut off, body_end)?;
    let qn = &bytes[0..off];

    // Skip `identity_discriminator` (not a top-level field on `Node`).
    skip_bincode_opt_str(bytes, &mut off, body_end)?;

    let ret_start = off;
    skip_bincode_opt_str(bytes, &mut off, body_end)?;
    let ret = &bytes[ret_start..off];

    let ch_bloom_start = off;
    skip_bincode_opt_str(bytes, &mut off, body_end)?;
    if off >= body_end {
        return None;
    }
    let bloom_tag = *bytes.get(off)?;
    off += 1;
    match bloom_tag {
        0 => {}
        1 => {
            off = off.checked_add(32)?;
            if off > body_end {
                return None;
            }
        }
        _ => return None,
    }
    let ch_bloom = &bytes[ch_bloom_start..off];

    let params_start = off;
    let count_end = off.checked_add(8)?;
    if count_end > body_end {
        return None;
    }
    let param_count = usize::try_from(u64::from_le_bytes(
        bytes.get(off..count_end)?.try_into().ok()?,
    ))
    .ok()?;
    off = count_end;
    for _ in 0..param_count {
        skip_bincode_str(bytes, &mut off, body_end)?;
        skip_bincode_opt_str(bytes, &mut off, body_end)?;
        skip_bincode_opt_str(bytes, &mut off, body_end)?;
    }
    let params = &bytes[params_start..off];

    if off > body_end {
        return None;
    }
    let props_and_labels = &bytes[off..body_end];
    Some(V3ExtensionSlices {
        qn,
        ret,
        ch_bloom,
        params,
        props_and_labels,
    })
}

/// Fixed-width node column (64 bytes).
///
/// Red-Green span packing (lossless write-back):
/// - [`Self::name_rel_offset`] replaces unused `_pad` at byte offset 18 (`u16::MAX` = none).
/// - [`Self::start_byte`] replaces unused `_pad_end` at byte offset 60 (`u32::MAX` = none).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NodeRow {
    pub(crate) id: [u8; 16],
    pub(crate) node_type: u16,
    /// Identifier start relative to [`Self::start_byte`] (`u16::MAX` = unknown / overflow).
    pub name_rel_offset: u16,
    pub(crate) name_off: u32,
    pub(crate) name_len: u32,
    pub(crate) file_path_off: u32,
    pub(crate) file_path_len: u32,
    pub(crate) signature_off: u32,
    pub(crate) signature_len: u32,
    pub(crate) start_line: u32,
    pub(crate) end_line: u32,
    pub(crate) extension_off: u32,
    pub(crate) extension_len: u32,
    /// Exact 0-indexed declaration start byte (`u32::MAX` = unknown).
    pub start_byte: u32,
}

impl NodeRow {
    /// Sentinel for missing [`Self::start_byte`].
    pub const START_BYTE_NONE: u32 = u32::MAX;
    /// Sentinel for missing / overflow [`Self::name_rel_offset`].
    pub const NAME_REL_NONE: u16 = u16::MAX;

    /// Reconstruct absolute `[name_start, name_end)` from Red-Green relative packing.
    ///
    /// `name` is the stored node name; when `name_token_len` is set it wins over
    /// `name.len()` (synthesized FQNs / overload suffixes).
    pub(crate) fn name_byte_span_parts(
        &self,
        name: &str,
        name_span_overflow: Option<(u32, u32)>,
        name_token_len: Option<u16>,
    ) -> Option<(u32, u32)> {
        if self.start_byte == Self::START_BYTE_NONE {
            return None;
        }
        if self.name_rel_offset != Self::NAME_REL_NONE {
            let start = self
                .start_byte
                .checked_add(u32::from(self.name_rel_offset))?;
            let len = name_token_len.map(u32::from).unwrap_or(name.len() as u32);
            Some((start, start.checked_add(len)?))
        } else {
            let (rel_start, len) = name_span_overflow?;
            let start = self.start_byte.checked_add(rel_start)?;
            Some((start, start.checked_add(len)?))
        }
    }
}

/// Fixed-width edge column (40 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct EdgeRow {
    pub(crate) from: [u8; 16],
    pub(crate) to: [u8; 16],
    pub(crate) edge_type: u8,
    pub(crate) _pad: [u8; 7],
}

/// Parsed columnar snapshot backed by mmap (no full graph deserialize at open).
///
/// Prefer [`Self::find_nodes_by_name`] and [`Self::edge_topology_typed`] for read-only access;
/// call [`Self::to_prepared`] only when a full in-memory backend is required.
pub struct ColumnarGraphMmap {
    mmap: Arc<Mmap>,
    schema_version: u32,
    format_version: u32,
    node_count: usize,
    edge_count: usize,
    digest_hex: String,
    offset_nodes: u64,
    offset_edges: u64,
    offset_strings: u64,
    offset_strings_len: u64,
    index_tail_off: usize,
    offset_extensions: u64,
    /// Zero-copy bidirectional CSR for v5+ snapshots (`None` on legacy v2–v4 files).
    csr: Option<CodeGraphCsr>,
    /// Byte offset of sparse `(out_edge_idx: u32, pad: [u8; 7], _reserved: u8)` entries (v5+).
    offset_edge_pads: usize,
    edge_pad_count: usize,
    #[allow(clippy::type_complexity)]
    parsed_indexes: Mutex<Option<Arc<(HashMap<String, Vec<Uuid>>, HashMap<NodeType, Vec<Uuid>>)>>>,
}

impl ColumnarGraphMmap {
    /// Open a columnar snapshot (v2–v5) from an already-mmapped file.
    pub fn open(mmap: Arc<Mmap>) -> Result<Self> {
        if mmap.len() < HEADER_SIZE {
            return Err(Error::SerdeError("columnar snapshot truncated".into()));
        }
        if mmap[0..4] != SNAPSHOT_MAGIC {
            return Err(Error::SerdeError("invalid graph snapshot magic".into()));
        }
        let version = u32::from_le_bytes([mmap[4], mmap[5], mmap[6], mmap[7]]);
        if !(2..=COLUMNAR_SNAPSHOT_VERSION).contains(&version) {
            return Err(Error::SerdeError(format!(
                "expected columnar snapshot version 2..={}, got {version}",
                COLUMNAR_SNAPSHOT_VERSION
            )));
        }

        let schema_version = u32::from_le_bytes([mmap[8], mmap[9], mmap[10], mmap[11]]);
        let read_u64 = |off: usize| -> u64 {
            let b = &mmap[off..off + 8];
            u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        };
        let node_count = read_u64(12) as usize;
        let edge_count = read_u64(20) as usize;
        let digest = std::str::from_utf8(&mmap[28..92])
            .map_err(|_| Error::SerdeError("columnar digest utf8".into()))?
            .trim_end_matches('\0')
            .to_string();

        let offset_nodes = read_u64(92);
        let offset_edges = read_u64(100);
        let offset_strings = read_u64(108);
        let offset_strings_len = read_u64(116);
        let offset_extensions = read_u64(128);

        let tail = &mmap[HEADER_SIZE..];
        let name_section = index_section_byte_len(tail, 0)?;
        index_section_byte_len(tail, name_section)?;

        let expected_nodes_end = (offset_nodes as usize)
            .checked_add(
                node_count
                    .checked_mul(NODE_ROW_SIZE)
                    .ok_or_else(|| Error::SerdeError("node column overflow".into()))?,
            )
            .ok_or_else(|| Error::SerdeError("node offset overflow".into()))?;
        if expected_nodes_end > mmap.len() {
            return Err(Error::SerdeError(
                "columnar snapshot column out of range".into(),
            ));
        }

        let (csr, offset_edge_pads, edge_pad_count) = if version >= 5 {
            let base = offset_edges as usize;
            let ptr_bytes = node_count
                .checked_add(1)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| Error::SerdeError("CSR row_ptr size overflow".into()))?;
            let edge_u32_bytes = edge_count
                .checked_mul(4)
                .ok_or_else(|| Error::SerdeError("CSR targets size overflow".into()))?;
            let off_row_ptr = base;
            let off_in_row_ptr = off_row_ptr
                .checked_add(ptr_bytes)
                .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?;
            let off_targets = off_in_row_ptr
                .checked_add(ptr_bytes)
                .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?;
            let off_in_targets = off_targets
                .checked_add(edge_u32_bytes)
                .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?;
            let off_edge_types = off_in_targets
                .checked_add(edge_u32_bytes)
                .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?;
            let off_in_edge_types = off_edge_types
                .checked_add(edge_count)
                .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?;
            let off_pad_hdr = align4(
                off_in_edge_types
                    .checked_add(edge_count)
                    .ok_or_else(|| Error::SerdeError("CSR offset overflow".into()))?,
            );
            if off_pad_hdr.saturating_add(4) > mmap.len() {
                return Err(Error::SerdeError(
                    "columnar snapshot CSR pad header out of range".into(),
                ));
            }
            let pad_count = u32::from_le_bytes([
                mmap[off_pad_hdr],
                mmap[off_pad_hdr + 1],
                mmap[off_pad_hdr + 2],
                mmap[off_pad_hdr + 3],
            ]) as usize;
            let off_pads = off_pad_hdr + 4;
            let end_pads = off_pads
                .checked_add(
                    pad_count
                        .checked_mul(SPARSE_EDGE_PAD_SIZE)
                        .ok_or_else(|| Error::SerdeError("CSR pad table overflow".into()))?,
                )
                .ok_or_else(|| Error::SerdeError("CSR pad offset overflow".into()))?;
            if end_pads > mmap.len() {
                return Err(Error::SerdeError(
                    "columnar snapshot CSR pad table out of range".into(),
                ));
            }
            let csr = CodeGraphCsr::from_mmap(
                Arc::clone(&mmap),
                node_count,
                edge_count,
                off_row_ptr,
                off_in_row_ptr,
                off_targets,
                off_in_targets,
                off_edge_types,
                off_in_edge_types,
            )?;
            (Some(csr), off_pads, pad_count)
        } else {
            let expected_edges_end = (offset_edges as usize)
                .checked_add(
                    edge_count
                        .checked_mul(EDGE_ROW_SIZE)
                        .ok_or_else(|| Error::SerdeError("edge column overflow".into()))?,
                )
                .ok_or_else(|| Error::SerdeError("edge offset overflow".into()))?;
            if expected_edges_end > mmap.len() {
                return Err(Error::SerdeError(
                    "columnar snapshot column out of range".into(),
                ));
            }
            (None, 0, 0)
        };

        Ok(Self {
            mmap,
            schema_version,
            format_version: version,
            node_count,
            edge_count,
            digest_hex: digest,
            offset_nodes,
            offset_edges,
            offset_strings,
            offset_strings_len,
            index_tail_off: HEADER_SIZE,
            offset_extensions,
            csr,
            offset_edge_pads,
            edge_pad_count,
            parsed_indexes: Mutex::new(None),
        })
    }

    #[allow(clippy::type_complexity)]
    fn parsed_indexes(
        &self,
    ) -> Result<Arc<(HashMap<String, Vec<Uuid>>, HashMap<NodeType, Vec<Uuid>>)>> {
        let mut guard = self
            .parsed_indexes
            .lock()
            .map_err(|e| Error::SerdeError(e.to_string()))?;
        if guard.is_none() {
            let tail = &self.mmap[self.index_tail_off..];
            let (name_index, name_consumed) = read_index_section(tail, 0)?;
            let (type_index, _) = read_type_index_section(tail, name_consumed)?;
            *guard = Some(Arc::new((name_index, type_index)));
        }
        Ok(Arc::clone(guard.as_ref().unwrap()))
    }

    /// O(log N) lookup in the sorted node column (no reverse index heap allocation).
    pub fn find_node_index(&self, target_id: Uuid) -> Option<usize> {
        let target_bytes = target_id.as_bytes();
        let base = self.offset_nodes as usize;
        let mut low = 0usize;
        let mut high = self.node_count;
        while low < high {
            let mid = low + (high - low) / 2;
            let row = read_node_row(self.mmap.as_ref(), base, mid).ok()?;
            match row.id.as_slice().cmp(target_bytes) {
                Ordering::Less => low = mid + 1,
                Ordering::Greater => high = mid,
                Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    /// On-disk columnar format version (older versions remain readable).
    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    /// Graph schema version stored in the snapshot header.
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// Number of nodes in the snapshot.
    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// Number of edges in the snapshot.
    pub fn edge_count(&self) -> usize {
        self.edge_count
    }

    /// BLAKE3 content digest for cache invalidation.
    pub fn content_digest(&self) -> &str {
        &self.digest_hex
    }

    /// Shared Arc to lazy-parsed name/type indexes (no HashMap clone).
    ///
    /// Prefer this for structured query hot paths. [`Self::name_index`] / [`Self::type_index`]
    /// clone the maps and are intended for hydration / one-shot tooling only.
    #[allow(clippy::type_complexity)]
    pub fn indexes_shared(
        &self,
    ) -> Result<Arc<(HashMap<String, Vec<Uuid>>, HashMap<NodeType, Vec<Uuid>>)>> {
        self.parsed_indexes()
    }

    /// Name → node id index (lazy-parsed from mmap on first access).
    ///
    /// Clones the map — prefer [`Self::indexes_shared`] on query hot paths.
    pub fn name_index(&self) -> Result<HashMap<String, Vec<Uuid>>> {
        Ok(self.parsed_indexes()?.0.clone())
    }

    /// Node type → node id index (lazy-parsed from mmap on first access).
    ///
    /// Clones the map — prefer [`Self::indexes_shared`] on query hot paths.
    pub fn type_index(&self) -> Result<HashMap<NodeType, Vec<Uuid>>> {
        Ok(self.parsed_indexes()?.1.clone())
    }

    /// Clone embedded indexes for backend hydration.
    pub fn prepared_indexes(&self) -> Result<PreparedIndexes> {
        let indexes = self.parsed_indexes()?;
        Ok(PreparedIndexes {
            name_index: indexes.0.clone(),
            type_index: indexes.1.clone(),
        })
    }

    /// Iterate `(column_index, node_id)` pairs without materializing nodes.
    pub fn node_ids_by_index(&self) -> impl Iterator<Item = (usize, Uuid)> + '_ {
        (0..self.node_count).filter_map(|idx| self.node_id_at(idx).ok().map(|id| (idx, id)))
    }

    /// Borrow the zero-copy bidirectional CSR when backed by a v5+ snapshot.
    #[inline]
    pub fn csr(&self) -> Option<&CodeGraphCsr> {
        self.csr.as_ref()
    }

    /// Cheaply clone the zero-copy CSR (`O(1)` `Arc::clone` on v5+ snapshots).
    #[inline]
    pub fn csr_cloned(&self) -> Option<CodeGraphCsr> {
        self.csr.clone()
    }

    fn read_sparse_edge_pad(&self, entry_idx: usize) -> (u32, [u8; 7]) {
        let off = self.offset_edge_pads + entry_idx * SPARSE_EDGE_PAD_SIZE;
        let b = &self.mmap[off..off + SPARSE_EDGE_PAD_SIZE];
        let out_edge_idx = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let mut pad = [0u8; 7];
        pad.copy_from_slice(&b[4..11]);
        (out_edge_idx, pad)
    }

    /// Read typed edge topology directly from mmap columns.
    pub fn edge_topology_typed(&self) -> Result<Vec<(Uuid, Uuid, EdgeType)>> {
        let mut out = Vec::with_capacity(self.edge_count);
        self.for_each_edge(|from, to, edge_type| {
            out.push((from, to, edge_type));
            Ok(())
        })?;
        Ok(out)
    }

    /// Stream directed edges as dense `(src_idx, dst_idx, EdgeType)` without UUID lookups.
    pub fn for_each_edge_indexed(
        &self,
        mut f: impl FnMut(u32, u32, EdgeType) -> Result<()>,
    ) -> Result<()> {
        if let Some(csr) = &self.csr {
            for src in 0..self.node_count as u32 {
                let (targets, types) = csr.out_neighbors(src);
                for (i, &dst) in targets.iter().enumerate() {
                    f(src, dst, edge_type_from_u8(types[i])?)?;
                }
            }
            return Ok(());
        }
        for idx in 0..self.edge_count {
            let (from, to, edge_type) = self.edge_at(idx)?;
            if let (Some(src), Some(dst)) = (self.find_node_index(from), self.find_node_index(to)) {
                f(src as u32, dst as u32, edge_type)?;
            }
        }
        Ok(())
    }

    /// Stream edge rows without allocating a full topology `Vec`.
    pub fn for_each_edge(
        &self,
        mut f: impl FnMut(Uuid, Uuid, EdgeType) -> Result<()>,
    ) -> Result<()> {
        if let Some(csr) = &self.csr {
            for src in 0..self.node_count {
                let (targets, types) = csr.out_neighbors(src as u32);
                if targets.is_empty() {
                    continue;
                }
                let from = self.node_id_at(src)?;
                for (i, &dst) in targets.iter().enumerate() {
                    let to = self.node_id_at(dst as usize)?;
                    f(from, to, edge_type_from_u8(types[i])?)?;
                }
            }
            return Ok(());
        }
        for idx in 0..self.edge_count {
            let (from, to, edge_type) = self.edge_at(idx)?;
            f(from, to, edge_type)?;
        }
        Ok(())
    }

    /// Stream edges along with their optional 7-byte compact metadata pad.
    pub(crate) fn for_each_edge_with_pad(
        &self,
        mut f: impl FnMut(Uuid, Uuid, EdgeType, [u8; 7]) -> Result<()>,
    ) -> Result<()> {
        if let Some(csr) = &self.csr {
            let rp = csr.row_ptr();
            let targets = csr.targets();
            let types = csr.edge_types();
            let mut pad_cursor = 0usize;
            let mut next_pad = (self.edge_pad_count > 0).then(|| self.read_sparse_edge_pad(0));

            for src in 0..self.node_count {
                let start = (rp[src] as usize).min(targets.len());
                let end = (rp[src + 1] as usize).clamp(start, targets.len());
                if start == end {
                    continue;
                }
                let from = self.node_id_at(src)?;
                for out_idx in start..end {
                    let to = self.node_id_at(targets[out_idx] as usize)?;
                    let et = edge_type_from_u8(types[out_idx])?;
                    let pad = if let Some((p_idx, p_bytes)) = next_pad
                        && p_idx as usize == out_idx
                    {
                        pad_cursor += 1;
                        next_pad = (pad_cursor < self.edge_pad_count)
                            .then(|| self.read_sparse_edge_pad(pad_cursor));
                        p_bytes
                    } else {
                        [0u8; 7]
                    };
                    f(from, to, et, pad)?;
                }
            }
            return Ok(());
        }
        for idx in 0..self.edge_count {
            let row = read_edge_row(self.mmap.as_ref(), self.offset_edges as usize, idx)?;
            f(
                Uuid::from_bytes(row.from),
                Uuid::from_bytes(row.to),
                edge_type_from_u8(row.edge_type)?,
                row._pad,
            )?;
        }
        Ok(())
    }

    /// Read one edge row by column index.
    pub fn edge_at(&self, idx: usize) -> Result<(Uuid, Uuid, EdgeType)> {
        if idx >= self.edge_count {
            return Err(Error::SerdeError(format!(
                "edge index {idx} out of range (count={})",
                self.edge_count
            )));
        }
        if let Some(csr) = &self.csr {
            let rp = csr.row_ptr();
            let src = rp
                .partition_point(|&p| (p as usize) <= idx)
                .saturating_sub(1);
            let dst = csr.targets()[idx] as usize;
            let ty = edge_type_from_u8(csr.edge_types()[idx])?;
            return Ok((self.node_id_at(src)?, self.node_id_at(dst)?, ty));
        }
        let row = read_edge_row(self.mmap.as_ref(), self.offset_edges as usize, idx)?;
        Ok((
            Uuid::from_bytes(row.from),
            Uuid::from_bytes(row.to),
            edge_type_from_u8(row.edge_type)?,
        ))
    }

    /// Node id at column index (no string pool reads).
    pub fn node_id_at(&self, idx: usize) -> Result<Uuid> {
        if idx >= self.node_count {
            return Err(Error::SerdeError(format!(
                "node index {idx} out of range (count={})",
                self.node_count
            )));
        }
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        Ok(Uuid::from_bytes(row.id))
    }

    /// Definition line span `(start, end)` (1-based, `None` when unset) at
    /// column index — hot row read only, no string pool or extension access.
    pub fn node_lines_at(&self, idx: usize) -> Result<(Option<usize>, Option<usize>)> {
        let row = self.node_row_at(idx)?;
        Ok((
            (row.start_line > 0).then_some(row.start_line as usize),
            (row.end_line > 0).then_some(row.end_line as usize),
        ))
    }

    /// Materialize a single node by column index.
    pub fn materialize_node_at(&self, idx: usize) -> Result<Node> {
        self.materialize_node(idx)
    }

    /// Direct `(name, file_path)` read at column index without allocating `Node` / `SharedStr`.
    pub fn node_name_and_path_at(&self, idx: usize) -> Result<(String, Option<String>)> {
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        let name = read_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.name_off,
            row.name_len,
        )?;
        let file_path = optional_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.file_path_off,
            row.file_path_len,
        )?;
        Ok((name, file_path))
    }

    /// Hot-column node view (name / type / file / lines) without decoding the cold extension.
    ///
    /// Does **not** increment [`cold_ext_deserialization_count`]. Qualified name, parameters,
    /// properties, and labels are empty — suitable for topology / SCC labeling.
    pub fn materialize_node_hot_at(&self, idx: usize) -> Result<Node> {
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        let id = Uuid::from_bytes(row.id);
        let name = read_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.name_off,
            row.name_len,
        )?;
        let file_path = optional_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.file_path_off,
            row.file_path_len,
        )?;
        let signature = optional_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.signature_off,
            row.signature_len,
        )?;
        let start_byte = (row.start_byte != NodeRow::START_BYTE_NONE).then_some(row.start_byte);
        let ext_bytes = if row.extension_len > 0 && start_byte.is_some() {
            let start = self.offset_extensions as usize + row.extension_off as usize;
            let end = start + row.extension_len as usize;
            (end <= self.mmap.len()).then(|| &self.mmap[start..end])
        } else {
            None
        };
        let (end_byte, name_span_overflow, name_token_len) =
            decode_extension_span_tail(ext_bytes, start_byte);

        Ok(Node {
            id,
            node_type: node_type_from_u16(row.node_type & NODE_TYPE_MASK)?,
            name: SharedStr::from(name),
            qualified_name: None,
            signature: signature.map(SharedStr::from),
            return_type: None,
            parameters: Vec::new(),
            code_hash: None,
            token_bloom: None,
            file_path: file_path.map(SharedStr::from),
            start_line: (row.start_line > 0).then_some(row.start_line as usize),
            end_line: (row.end_line > 0).then_some(row.end_line as usize),
            start_byte,
            end_byte,
            name_rel_offset: (row.name_rel_offset != NodeRow::NAME_REL_NONE)
                .then_some(row.name_rel_offset),
            name_span_overflow,
            name_token_len,
            properties: LazyStringMap::new(),
            labels: Vec::new(),
            visibility: self.node_visibility_at(idx)?,
        })
    }

    /// Fixed-width node row at column index (no string pool reads).
    pub(crate) fn node_row_at(&self, idx: usize) -> Result<NodeRow> {
        if idx >= self.node_count {
            return Err(Error::SerdeError(format!(
                "node index {idx} out of range (count={})",
                self.node_count
            )));
        }
        read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)
    }

    /// Borrow the node name from the string pool (no allocation, no cold_ext).
    pub fn node_name_str(&self, idx: usize) -> Result<&str> {
        let row = self.node_row_at(idx)?;
        string_at(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.name_off,
            row.name_len,
        )
    }

    /// Borrow the file path from the string pool (no allocation, no cold_ext).
    pub fn node_file_path_str(&self, idx: usize) -> Result<Option<&str>> {
        let row = self.node_row_at(idx)?;
        optional_string_at(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.file_path_off,
            row.file_path_len,
        )
    }

    /// Hot-column [`NodeType`] at index (no cold_ext).
    pub fn node_type_at(&self, idx: usize) -> Result<NodeType> {
        node_type_from_u16(self.node_row_at(idx)?.node_type & NODE_TYPE_MASK)
    }

    /// Packed bit: this symbol is a bodiless declaration (header prototype /
    /// interface signature). Hot column read — no `NodeExtension` decode.
    pub fn node_is_declaration_at(&self, idx: usize) -> Result<bool> {
        Ok(self.node_row_at(idx)?.node_type & NODE_DECLARATION_BIT != 0)
    }

    /// Normalized visibility bits packed in the `NodeRow.node_type` high bits
    /// (hot column read — no `NodeExtension` decode). Snapshots written
    /// before v4 carry zero bits, i.e. [`SymbolVisibility::Unknown`].
    pub fn node_visibility_at(&self, idx: usize) -> Result<rgctl_plugin_api::SymbolVisibility> {
        let raw = (self.node_row_at(idx)?.node_type >> NODE_VISIBILITY_SHIFT) & 0b11;
        Ok(match raw {
            1 => rgctl_plugin_api::SymbolVisibility::Public,
            2 => rgctl_plugin_api::SymbolVisibility::Private,
            3 => rgctl_plugin_api::SymbolVisibility::Internal,
            _ => rgctl_plugin_api::SymbolVisibility::Unknown,
        })
    }

    /// String pool base offset and byte length for [`string_at`].
    pub(crate) fn string_pool_bounds(&self) -> (usize, usize) {
        (
            self.offset_strings as usize,
            self.offset_strings_len as usize,
        )
    }

    /// Raw mmap bytes for zero-copy string pool reads.
    pub(crate) fn mmap_bytes(&self) -> &[u8] {
        self.mmap.as_ref()
    }

    /// Raw extension blob for a node row (no bincode decode).
    pub(crate) fn extension_bytes_at(&self, idx: usize) -> Result<Option<&[u8]>> {
        if idx >= self.node_count {
            return Err(Error::SerdeError(format!(
                "node index {idx} out of range (count={})",
                self.node_count
            )));
        }
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        if row.extension_len == 0 {
            return Ok(None);
        }
        let start = self.offset_extensions as usize + row.extension_off as usize;
        let end = start + row.extension_len as usize;
        if end > self.mmap.len() {
            return Err(Error::SerdeError("node extension out of range".into()));
        }
        Ok(Some(&self.mmap[start..end]))
    }

    /// Zero-alloc borrow of `NodeExtension::qualified_name` (first bincode field).
    ///
    /// Layout (bincode `serialize` / fixint): `u8` Option tag, then for `Some`
    /// a little-endian `u64` byte length and the UTF-8 payload. Does not
    /// deserialize the rest of the cold extension blob.
    pub fn node_qualified_name_str(&self, idx: usize) -> Result<Option<&str>> {
        let Some(bytes) = self.extension_bytes_at(idx)? else {
            return Ok(None);
        };
        borrowed_optional_string(bytes, &mut 0)
    }

    /// Borrow canonical identity without decoding parameters, properties or labels.
    pub fn node_identity_discriminator_str(&self, idx: usize) -> Result<Option<&str>> {
        if self.format_version < 3 {
            return Ok(None);
        }
        let Some(bytes) = self.extension_bytes_at(idx)? else {
            return Ok(None);
        };
        let mut offset = 0;
        borrowed_optional_string(bytes, &mut offset)?;
        borrowed_optional_string(bytes, &mut offset)
    }

    /// Whether a base node should be dropped for invalidated file paths (no full materialize).
    pub fn is_node_invalidated_at(
        &self,
        idx: usize,
        invalidated: &std::collections::HashSet<String>,
    ) -> Result<bool> {
        self.node_invalidated_at(idx, invalidated)
    }

    /// Whether a base node should be dropped for invalidated file paths (no full materialize).
    pub(crate) fn node_invalidated_at(
        &self,
        idx: usize,
        invalidated: &std::collections::HashSet<String>,
    ) -> Result<bool> {
        if invalidated.is_empty() {
            return Ok(false);
        }
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        let node_type = node_type_from_u16(row.node_type & NODE_TYPE_MASK)?;
        let name = string_at(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.name_off,
            row.name_len,
        )?;
        let file_path = optional_string_at(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.file_path_off,
            row.file_path_len,
        )?;
        Ok(node_matches_invalidated_path(
            file_path,
            name,
            node_type,
            invalidated,
        ))
    }

    /// Append a kept base node into a columnar build, copying extension bytes verbatim.
    ///
    /// On current-version (`COLUMNAR_SNAPSHOT_VERSION`) snapshots, hashes the exact
    /// `bincode::serialize(&Node)` representation directly from hot string-pool slices + raw
    /// extension slices without deserializing cold `NodeExtension` blobs
    /// (`0` `COLD_EXT_DESERIALIZATIONS`, `0` heap map/vec clones). Older snapshot versions
    /// materialize the node so packed `NodeRow.node_type` flags (`NODE_DECLARATION_BIT` /
    /// visibility bits) are re-encoded rather than copied as zero bits from pre-v4 rows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_node_for_build(
        &self,
        idx: usize,
        hasher: &mut blake3::Hasher,
        strings: &mut StringPool,
        extensions_blob: &mut Vec<u8>,
        name_index: &mut HashMap<String, Vec<Uuid>>,
        type_index: &mut HashMap<NodeType, Vec<Uuid>>,
        node_rows: &mut Vec<NodeRow>,
        scratch: &mut Vec<u8>,
    ) -> Result<()> {
        if self.format_version >= 4 {
            let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
            let id = Uuid::from_bytes(row.id);
            // Masked: v4 rows pack visibility/declaration bits into the
            // high bits — the digest hashes the pure `NodeType` enum so
            // digests stay identical across v3/v4 for the same node.
            let node_type = node_type_from_u16(row.node_type & NODE_TYPE_MASK)?;
            let name = string_at(
                self.mmap.as_ref(),
                self.offset_strings as usize,
                self.offset_strings_len as usize,
                row.name_off,
                row.name_len,
            )?;
            let file_path = optional_string_at(
                self.mmap.as_ref(),
                self.offset_strings as usize,
                self.offset_strings_len as usize,
                row.file_path_off,
                row.file_path_len,
            )?;
            let signature = optional_string_at(
                self.mmap.as_ref(),
                self.offset_strings as usize,
                self.offset_strings_len as usize,
                row.signature_off,
                row.signature_len,
            )?;
            let ext_bytes = self.extension_bytes_at(idx)?;
            let parsed_slices = match ext_bytes {
                Some(bytes) => split_v3_extension_slices(bytes),
                None => Some(V3ExtensionSlices {
                    qn: &[0],
                    ret: &[0],
                    ch_bloom: &[0, 0],
                    params: &[0; 8],
                    props_and_labels: &[0; 16],
                }),
            };
            if let Some(slices) = parsed_slices {
                let start_byte =
                    (row.start_byte != NodeRow::START_BYTE_NONE).then_some(row.start_byte);
                let (end_byte, name_span_overflow, name_token_len) =
                    decode_extension_span_tail(ext_bytes, start_byte);
                let start_line = (row.start_line > 0).then_some(row.start_line as usize);
                let end_line = (row.end_line > 0).then_some(row.end_line as usize);
                let name_rel_offset =
                    (row.name_rel_offset != NodeRow::NAME_REL_NONE).then_some(row.name_rel_offset);

                scratch.clear();
                bincode::serialize_into(&mut *scratch, &(id, node_type, name))
                    .map_err(bincode_err)?;
                scratch.extend_from_slice(slices.qn);
                bincode::serialize_into(&mut *scratch, &signature).map_err(bincode_err)?;
                scratch.extend_from_slice(slices.ret);
                scratch.extend_from_slice(slices.params);
                scratch.extend_from_slice(slices.ch_bloom);
                bincode::serialize_into(
                    &mut *scratch,
                    &(
                        file_path,
                        start_line,
                        end_line,
                        start_byte,
                        end_byte,
                        name_rel_offset,
                        name_span_overflow,
                        name_token_len,
                    ),
                )
                .map_err(bincode_err)?;
                scratch.extend_from_slice(slices.props_and_labels);
                // `Node.visibility` serializes after `labels` — emit it so
                // the reconstruction matches `bincode(&Node)` byte-for-byte
                // (digest stability between fresh writes and compaction).
                let visibility = self.node_visibility_at(idx)?;
                bincode::serialize_into(&mut *scratch, &visibility).map_err(bincode_err)?;
                hasher.update(scratch);

                let name_off = strings.intern(name);
                let file_path_off = strings.intern_opt(file_path);
                let signature_off = strings.intern_opt(signature);
                let extension_off = extensions_blob.len() as u32;
                let extension_len = match ext_bytes {
                    Some(bytes) => {
                        extensions_blob.extend_from_slice(bytes);
                        bytes.len() as u32
                    }
                    None => {
                        let start = extensions_blob.len();
                        bincode::serialize_into(&mut *extensions_blob, &NodeExtension::default())
                            .map_err(bincode_err)?;
                        (extensions_blob.len() - start) as u32
                    }
                };
                node_rows.push(NodeRow {
                    id: row.id,
                    node_type: row.node_type,
                    name_rel_offset: row.name_rel_offset,
                    name_off: name_off.off,
                    name_len: name_off.len,
                    file_path_off: file_path_off.off,
                    file_path_len: file_path_off.len,
                    signature_off: signature_off.off,
                    signature_len: signature_off.len,
                    start_line: row.start_line,
                    end_line: row.end_line,
                    extension_off,
                    extension_len,
                    start_byte: row.start_byte,
                });
                if let Some(ids) = name_index.get_mut(name) {
                    ids.push(id);
                } else {
                    name_index.insert(name.to_owned(), vec![id]);
                }
                if matches!(node_type, NodeType::Import | NodeType::Module)
                    && let Some(qualified) =
                        self.node_qualified_name_str(idx)?.filter(|q| *q != name)
                {
                    name_index.entry(qualified.to_owned()).or_default().push(id);
                }
                type_index.entry(node_type).or_default().push(id);
                return Ok(());
            }
        }

        let node = self.materialize_node(idx)?;
        scratch.clear();
        bincode::serialize_into(&mut *scratch, &node).map_err(bincode_err)?;
        let extension_bytes = if self.format_version >= 3 {
            self.extension_bytes_at(idx)?
        } else {
            None
        };
        append_node_columnar_prehashed(
            &node,
            scratch,
            hasher,
            strings,
            extensions_blob,
            name_index,
            type_index,
            node_rows,
            extension_bytes,
        )
    }

    /// Materialize a single node by id (reads cold extension blob).
    pub fn get_node(&self, id: Uuid) -> Result<Option<Node>> {
        let Some(idx) = self.find_node_index(id) else {
            return Ok(None);
        };
        Ok(Some(self.materialize_node(idx)?))
    }

    /// Find nodes by exact name via the embedded name index.
    pub fn find_nodes_by_name(&self, name: &str) -> Result<Vec<Node>> {
        let indexes = self.parsed_indexes()?;
        let Some(ids) = indexes.0.get(name) else {
            return Ok(Vec::new());
        };
        Ok(ids
            .iter()
            .filter_map(|id| {
                let idx = self.find_node_index(*id)?;
                self.materialize_node(idx).ok()
            })
            .collect())
    }

    fn materialize_node(&self, idx: usize) -> Result<Node> {
        let row = read_node_row(self.mmap.as_ref(), self.offset_nodes as usize, idx)?;
        let id = Uuid::from_bytes(row.id);
        let name = read_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.name_off,
            row.name_len,
        )?;
        let file_path = optional_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.file_path_off,
            row.file_path_len,
        )?;
        let signature = optional_string(
            self.mmap.as_ref(),
            self.offset_strings as usize,
            self.offset_strings_len as usize,
            row.signature_off,
            row.signature_len,
        )?;
        let extension = if row.extension_len > 0 {
            let start = self.offset_extensions as usize + row.extension_off as usize;
            let end = start + row.extension_len as usize;
            if end > self.mmap.len() {
                return Err(Error::SerdeError("node extension out of range".into()));
            }
            COLD_EXT_DESERIALIZATIONS.fetch_add(1, AtomicOrdering::Relaxed);
            decode_node_extension(&self.mmap[start..end], self.format_version)?
        } else {
            NodeExtension::default()
        };

        let start_byte = (row.start_byte != NodeRow::START_BYTE_NONE).then_some(row.start_byte);
        let end_byte = extension.end_byte_for(start_byte);
        let name_span_overflow = extension.overflow_opt();
        let name_token_len = extension.token_len_opt();

        if extension.identity_discriminator.as_deref()
            != extension
                .properties
                .get("callable_identity")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            && self.format_version >= 3
        {
            return Err(Error::SerdeError(
                "node identity prefix disagrees with properties".into(),
            ));
        }
        Ok(Node {
            id,
            node_type: node_type_from_u16(row.node_type & NODE_TYPE_MASK)?,
            name: SharedStr::from(name),
            qualified_name: extension.qualified_name.map(SharedStr::from),
            signature: signature.map(SharedStr::from),
            return_type: extension.return_type.map(SharedStr::from),
            parameters: extension.parameters,
            code_hash: extension.code_hash.map(SharedStr::from),
            token_bloom: extension.token_bloom,
            file_path: file_path.map(SharedStr::from),
            start_line: (row.start_line > 0).then_some(row.start_line as usize),
            end_line: (row.end_line > 0).then_some(row.end_line as usize),
            start_byte,
            end_byte,
            name_rel_offset: (row.name_rel_offset != NodeRow::NAME_REL_NONE)
                .then_some(row.name_rel_offset),
            name_span_overflow,
            name_token_len,
            properties: extension.properties,
            labels: extension.labels,
            visibility: self.node_visibility_at(idx)?,
        })
    }

    /// Red-tree declaration and identifier byte spans for `node_id`, when present.
    ///
    /// Returns `((decl_start, decl_end), (name_start, name_end))` — either half may be `None`.
    #[allow(clippy::type_complexity)]
    pub fn node_byte_span(
        &self,
        node_id: uuid::Uuid,
    ) -> Result<(Option<(u32, u32)>, Option<(u32, u32)>)> {
        let idx = self
            .find_node_index(node_id)
            .ok_or_else(|| Error::SerdeError(format!("unknown node id {node_id}")))?;
        let row = self.node_row_at(idx)?;
        let name = self.node_name_str(idx)?;
        let start_byte = (row.start_byte != NodeRow::START_BYTE_NONE).then_some(row.start_byte);
        let ext_bytes = self.extension_bytes_at(idx)?;
        let (end_byte, overflow, token_len) = decode_extension_span_tail(ext_bytes, start_byte);
        let decl = start_byte.zip(end_byte);
        let name_span = row.name_byte_span_parts(name, overflow, token_len);
        Ok((decl, name_span))
    }

    /// Materialize a full [`PreparedGraphSnapshot`] (explicit hydrate / legacy API).
    pub fn to_prepared(&self) -> Result<PreparedGraphSnapshot> {
        let mut nodes = Vec::with_capacity(self.node_count);
        for idx in 0..self.node_count {
            nodes.push(self.materialize_node(idx)?);
        }
        let mut edges = Vec::with_capacity(self.edge_count);
        self.for_each_edge_with_pad(|from, to, edge_type, pad| {
            edges.push(edge_from_parts(from, to, edge_type, pad));
            Ok(())
        })?;
        Ok(PreparedGraphSnapshot {
            schema_version: self.schema_version,
            nodes,
            edges,
            indexes: self.prepared_indexes()?,
            content_digest: self.digest_hex.clone(),
        })
    }
}

impl PreparedGraphSnapshot {
    /// Write columnar snapshot (default write path).
    pub fn write_columnar_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut sorted_nodes: Vec<&Node> = self.nodes.iter().collect();
        sorted_nodes.sort_by_key(|n| n.id);
        sorted_nodes.dedup_by_key(|n| n.id);

        let mut strings = StringPool::new();
        let mut node_rows = Vec::with_capacity(sorted_nodes.len());
        let mut extensions_blob = Vec::new();
        let mut ext_scratch = Vec::with_capacity(256);

        for node in sorted_nodes {
            let name_off = strings.intern(&node.name);
            let file_path_off = strings.intern_opt(node.file_path.as_deref());
            let signature_off = strings.intern_opt(node.signature.as_deref());
            let extension = NodeExtensionRef::from_node(node);
            ext_scratch.clear();
            bincode::serialize_into(&mut ext_scratch, &extension).map_err(bincode_err)?;
            let extension_off = extensions_blob.len() as u32;
            let extension_len = ext_scratch.len() as u32;
            extensions_blob.extend_from_slice(&ext_scratch);

            node_rows.push(node_to_row(
                node,
                name_off,
                file_path_off,
                signature_off,
                extension_off,
                extension_len,
            ));
        }

        let mut edge_meta: Vec<(Uuid, Uuid, u8, [u8; 7])> = Vec::with_capacity(self.edges.len());
        for edge in &self.edges {
            edge_meta.push((
                edge.from,
                edge.to,
                edge_type_to_u8(edge.edge_type),
                encode_edge_pad(edge),
            ));
        }
        edge_meta.sort_by_key(|e| (e.0, e.1, e.2, e.3));
        edge_meta.dedup_by(|dup, kept| {
            let same = dup.0 == kept.0 && dup.1 == kept.1 && dup.2 == kept.2;
            if same {
                merge_duplicate_edge_pad(&mut kept.3, dup.3);
            }
            same
        });

        let mut indexed_edges = Vec::with_capacity(edge_meta.len());
        let mut cached_from: Option<([u8; 16], u32)> = None;
        for (from, to, code, pad) in edge_meta {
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
            indexed_edges.push((src, dst, code, pad));
        }
        let (csr, sparse_pads) =
            CodeGraphCsr::from_indexed_edges_with_pads(node_rows.len(), &indexed_edges);

        let tmp = path.with_file_name(format!(
            "{}.tmp",
            path.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_else(|| "graph.snapshot.bin".into())
        ));
        write_columnar_assembled_csr_with_schema(
            &tmp,
            self.schema_version,
            &node_rows,
            &csr,
            &sparse_pads,
            &strings,
            &extensions_blob,
            &self.indexes.name_index,
            &self.indexes.type_index,
            &self.content_digest,
        )?;
        std::fs::rename(&tmp, path).inspect_err(|_e| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        Ok(())
    }
}

pub(crate) struct StringPool {
    pub(crate) bytes: Vec<u8>,
    offsets: HashMap<u64, StrRef>,
}

#[derive(Clone, Copy)]
pub(crate) struct StrRef {
    pub(crate) off: u32,
    pub(crate) len: u32,
}

impl StringPool {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            offsets: HashMap::new(),
        }
    }

    pub(crate) fn intern(&mut self, s: &str) -> StrRef {
        let hash = hash_string_key(s);
        if let Some(&existing) = self.offsets.get(&hash)
            && self.str_at(existing) == s
        {
            return existing;
        }
        let off = self.bytes.len() as u32;
        let bytes = s.as_bytes();
        self.bytes.extend_from_slice(bytes);
        let str_ref = StrRef {
            off,
            len: bytes.len() as u32,
        };
        self.offsets.insert(hash, str_ref);
        str_ref
    }

    pub(crate) fn intern_opt(&mut self, s: Option<&str>) -> StrRef {
        match s {
            Some(v) => self.intern(v),
            None => StrRef { off: 0, len: 0 },
        }
    }

    fn str_at(&self, reference: StrRef) -> &str {
        let start = reference.off as usize;
        let end = start + reference.len as usize;
        std::str::from_utf8(&self.bytes[start..end]).expect("string pool utf8")
    }
}

fn hash_string_key(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

fn read_node_row(mmap: &[u8], base: usize, idx: usize) -> Result<NodeRow> {
    let start = base + idx * NODE_ROW_SIZE;
    let end = start + NODE_ROW_SIZE;
    if end > mmap.len() {
        return Err(Error::SerdeError("node row out of range".into()));
    }
    let mut row = std::mem::MaybeUninit::<NodeRow>::uninit();
    // SAFETY: NodeRow is #[repr(C)] with fixed NODE_ROW_SIZE; bounds checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(
            mmap.as_ptr().add(start),
            row.as_mut_ptr() as *mut u8,
            NODE_ROW_SIZE,
        );
        Ok(row.assume_init())
    }
}

fn read_edge_row(mmap: &[u8], base: usize, idx: usize) -> Result<EdgeRow> {
    let start = base + idx * EDGE_ROW_SIZE;
    let end = start + EDGE_ROW_SIZE;
    if end > mmap.len() {
        return Err(Error::SerdeError("edge row out of range".into()));
    }
    let mut row = std::mem::MaybeUninit::<EdgeRow>::uninit();
    // SAFETY: EdgeRow is #[repr(C)] with fixed EDGE_ROW_SIZE; bounds checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(
            mmap.as_ptr().add(start),
            row.as_mut_ptr() as *mut u8,
            EDGE_ROW_SIZE,
        );
        Ok(row.assume_init())
    }
}

/// Borrow a UTF-8 string from the mmap string pool without allocating.
pub(crate) fn string_at(
    mmap: &[u8],
    base: usize,
    len_limit: usize,
    off: u32,
    len: u32,
) -> Result<&str> {
    if len == 0 {
        return Ok("");
    }
    let start = base + off as usize;
    let end = start + len as usize;
    if end > base + len_limit || end > mmap.len() {
        return Err(Error::SerdeError("string pool out of range".into()));
    }
    std::str::from_utf8(&mmap[start..end])
        .map_err(|e| Error::SerdeError(format!("string utf8: {e}")))
}

/// Optional string pool slice (`None` when `len == 0`).
pub(crate) fn optional_string_at(
    mmap: &[u8],
    base: usize,
    len_limit: usize,
    off: u32,
    len: u32,
) -> Result<Option<&str>> {
    if len == 0 {
        return Ok(None);
    }
    Ok(Some(string_at(mmap, base, len_limit, off, len)?))
}

fn read_string(mmap: &[u8], base: usize, len_limit: usize, off: u32, len: u32) -> Result<String> {
    Ok(string_at(mmap, base, len_limit, off, len)?.to_string())
}

fn optional_string(
    mmap: &[u8],
    base: usize,
    len_limit: usize,
    off: u32,
    len: u32,
) -> Result<Option<String>> {
    optional_string_at(mmap, base, len_limit, off, len).map(|opt| opt.map(str::to_string))
}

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
    let s = norm.as_ref();
    if invalidated.contains(s) {
        return true;
    }

    for (idx, byte) in s.bytes().enumerate() {
        if byte == b'/' && invalidated.contains(&s[idx + 1..]) {
            return true;
        }
    }
    false
}

fn index_section_byte_len(tail: &[u8], cursor: usize) -> Result<usize> {
    if cursor + 8 > tail.len() {
        return Err(Error::SerdeError("index section truncated".into()));
    }
    let len = u64::from_le_bytes(tail[cursor..cursor + 8].try_into().unwrap()) as usize;
    let end = cursor + 8 + len;
    if end > tail.len() {
        return Err(Error::SerdeError("index section payload truncated".into()));
    }
    Ok(end - cursor)
}

fn read_index_section(tail: &[u8], cursor: usize) -> Result<(HashMap<String, Vec<Uuid>>, usize)> {
    if cursor + 8 > tail.len() {
        return Err(Error::SerdeError("name index truncated".into()));
    }
    let len = u64::from_le_bytes(tail[cursor..cursor + 8].try_into().unwrap()) as usize;
    let start = cursor + 8;
    let end = start + len;
    if end > tail.len() {
        return Err(Error::SerdeError("name index payload truncated".into()));
    }
    let index: HashMap<String, Vec<Uuid>> =
        bincode::deserialize(&tail[start..end]).map_err(bincode_err)?;
    Ok((index, 8 + len))
}

fn read_type_index_section(
    tail: &[u8],
    cursor: usize,
) -> Result<(HashMap<NodeType, Vec<Uuid>>, usize)> {
    if cursor + 8 > tail.len() {
        return Err(Error::SerdeError("type index truncated".into()));
    }
    let len = u64::from_le_bytes(tail[cursor..cursor + 8].try_into().unwrap()) as usize;
    let start = cursor + 8;
    let end = start + len;
    if end > tail.len() {
        return Err(Error::SerdeError("type index payload truncated".into()));
    }
    let index: HashMap<NodeType, Vec<Uuid>> =
        bincode::deserialize(&tail[start..end]).map_err(bincode_err)?;
    Ok((index, 8 + len))
}

fn encode_node_row(row: &NodeRow) -> [u8; NODE_ROW_SIZE] {
    let mut buf = [0u8; NODE_ROW_SIZE];
    buf[0..16].copy_from_slice(&row.id);
    buf[16..18].copy_from_slice(&row.node_type.to_le_bytes());
    buf[18..20].copy_from_slice(&row.name_rel_offset.to_le_bytes());
    buf[20..24].copy_from_slice(&row.name_off.to_le_bytes());
    buf[24..28].copy_from_slice(&row.name_len.to_le_bytes());
    buf[28..32].copy_from_slice(&row.file_path_off.to_le_bytes());
    buf[32..36].copy_from_slice(&row.file_path_len.to_le_bytes());
    buf[36..40].copy_from_slice(&row.signature_off.to_le_bytes());
    buf[40..44].copy_from_slice(&row.signature_len.to_le_bytes());
    buf[44..48].copy_from_slice(&row.start_line.to_le_bytes());
    buf[48..52].copy_from_slice(&row.end_line.to_le_bytes());
    buf[52..56].copy_from_slice(&row.extension_off.to_le_bytes());
    buf[56..60].copy_from_slice(&row.extension_len.to_le_bytes());
    buf[60..64].copy_from_slice(&row.start_byte.to_le_bytes());
    buf
}

pub(crate) fn encode_edge_pad(edge: &Edge) -> [u8; 7] {
    if edge.properties.is_empty() {
        return [0u8; 7];
    }
    let mut pad = [0u8; 7];
    if edge.edge_type == EdgeType::CoChangesWith {
        let count = edge
            .properties
            .get("cochange_count")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
            .min(u32::from(u16::MAX)) as u16;
        let jaccard_bp = edge
            .properties
            .get("jaccard")
            .and_then(|s| s.parse::<f32>().ok())
            .map(|j| (j * 10_000.0).round().clamp(0.0, 10_000.0) as u16)
            .unwrap_or(0);
        pad[0..2].copy_from_slice(&count.to_le_bytes());
        pad[2..4].copy_from_slice(&jaccard_bp.to_le_bytes());
    }
    if edge.properties.get("cross_repo").map(String::as_str) == Some("true") {
        pad[4] = 1;
    }
    if let Some(line) = edge
        .properties
        .get("call_site_line")
        .and_then(|s| s.parse::<u32>().ok())
    {
        let line_u16 = line.min(u32::from(u16::MAX)) as u16;
        pad[5..7].copy_from_slice(&line_u16.to_le_bytes());
    }
    pad
}

/// Fold a duplicate `(from, to, edge_type)` edge's pad into the one being kept.
///
/// The columnar snapshot stores one row per `(from, to, edge_type)`, so duplicate
/// edges (e.g. two calls from the same caller to the same callee) must be merged.
/// The merge is field by field and commutative/associative, so the result does not
/// depend on input order, thread scheduling or sort-run splits (P11), and an empty
/// field never shadows a real one:
///
/// - `call_site_line` (`pad[5..7]`): smallest non-zero line, i.e. the first call site.
/// - `cross_repo` (`pad[4]`): set if set on any duplicate.
/// - co-change (`pad[0..4]`): the larger `(cochange_count, jaccard)` pair.
///
/// Shared by every columnar writer (backend, prepared, nodes/edges, compactor,
/// spill) so they all agree on the surviving metadata.
#[inline]
pub(crate) fn merge_duplicate_edge_pad(kept: &mut [u8; 7], duplicate: [u8; 7]) {
    let u16_at = |p: &[u8; 7], i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    if (u16_at(&duplicate, 0), u16_at(&duplicate, 2)) > (u16_at(kept, 0), u16_at(kept, 2)) {
        kept[0..4].copy_from_slice(&duplicate[0..4]);
    }
    kept[4] |= duplicate[4];
    let (kept_line, dup_line) = (u16_at(kept, 5), u16_at(&duplicate, 5));
    if dup_line != 0 && (kept_line == 0 || dup_line < kept_line) {
        kept[5..7].copy_from_slice(&duplicate[5..7]);
    }
}

pub(crate) fn edge_from_parts(from: Uuid, to: Uuid, edge_type: EdgeType, pad: [u8; 7]) -> Edge {
    let mut edge = Edge::new(from, to, edge_type);
    if pad != [0u8; 7] {
        if edge_type == EdgeType::CoChangesWith {
            let count = u16::from_le_bytes([pad[0], pad[1]]);
            let jaccard_bp = u16::from_le_bytes([pad[2], pad[3]]);
            if count > 0 || jaccard_bp > 0 {
                edge.properties
                    .insert("cochange_count".to_string(), count.to_string());
                edge.properties.insert(
                    "jaccard".to_string(),
                    format!("{:.4}", f32::from(jaccard_bp) / 10_000.0),
                );
            }
        }
        if pad[4] == 1 {
            edge.properties
                .insert("cross_repo".to_string(), "true".to_string());
        }
        let line = u16::from_le_bytes([pad[5], pad[6]]);
        if line > 0 {
            edge.properties
                .insert("call_site_line".to_string(), line.to_string());
        }
    }
    edge
}

#[cfg(test)]
fn encode_edge_row(row: &EdgeRow) -> [u8; EDGE_ROW_SIZE] {
    let mut buf = [0u8; EDGE_ROW_SIZE];
    buf[0..16].copy_from_slice(&row.from);
    buf[16..32].copy_from_slice(&row.to);
    buf[32] = row.edge_type;
    buf[33..40].copy_from_slice(&row._pad);
    buf
}

/// Binary-search sorted `node_rows` for `target_id` bytes (`O(log N)`).
#[inline]
pub(crate) fn find_node_row_index(node_rows: &[NodeRow], target_id: &[u8; 16]) -> Option<u32> {
    node_rows
        .binary_search_by(|row| row.id.cmp(target_id))
        .ok()
        .map(|i| i as u32)
}

pub(crate) fn node_type_to_u16(t: NodeType) -> u16 {
    match t {
        NodeType::Function => 0,
        NodeType::Class => 1,
        NodeType::Struct => 2,
        NodeType::Enum => 3,
        NodeType::Interface => 4,
        NodeType::Module => 5,
        NodeType::Variable => 6,
        NodeType::File => 7,
        NodeType::ConfigKey => 8,
        NodeType::TypeAlias => 9,
        NodeType::Macro => 10,
        NodeType::Import => 11,
        NodeType::Table => 12,
        NodeType::Dependency => 13,
        NodeType::Job => 14,
        NodeType::BuildStep => 15,
        NodeType::AnsiblePlaybook => 16,
        NodeType::AnsiblePlay => 17,
        NodeType::AnsibleTask => 18,
        NodeType::AnsibleRole => 19,
        NodeType::AnsibleHandler => 20,
        NodeType::AnsibleVariable => 21,
        NodeType::AnsibleTemplate => 22,
        NodeType::ChefCookbook => 23,
        NodeType::ChefRecipe => 24,
        NodeType::ChefResource => 25,
        NodeType::ChefAttribute => 26,
        NodeType::ChefTemplate => 27,
        NodeType::ChefCustomResource => 28,
        NodeType::PuppetModule => 29,
        NodeType::PuppetClass => 30,
        NodeType::PuppetDefinedType => 31,
        NodeType::PuppetResource => 32,
        NodeType::PuppetVariable => 33,
        NodeType::PuppetFact => 34,
        NodeType::Annotation => 35,
        // 36/37 were KantraRuleset/KantraRule (retired); do not reuse.
        NodeType::PuppetNode => 38,
    }
}

pub(crate) fn node_type_from_u16(v: u16) -> Result<NodeType> {
    Ok(match v {
        0 => NodeType::Function,
        1 => NodeType::Class,
        2 => NodeType::Struct,
        3 => NodeType::Enum,
        4 => NodeType::Interface,
        5 => NodeType::Module,
        6 => NodeType::Variable,
        7 => NodeType::File,
        8 => NodeType::ConfigKey,
        9 => NodeType::TypeAlias,
        10 => NodeType::Macro,
        11 => NodeType::Import,
        12 => NodeType::Table,
        13 => NodeType::Dependency,
        14 => NodeType::Job,
        15 => NodeType::BuildStep,
        16 => NodeType::AnsiblePlaybook,
        17 => NodeType::AnsiblePlay,
        18 => NodeType::AnsibleTask,
        19 => NodeType::AnsibleRole,
        20 => NodeType::AnsibleHandler,
        21 => NodeType::AnsibleVariable,
        22 => NodeType::AnsibleTemplate,
        23 => NodeType::ChefCookbook,
        24 => NodeType::ChefRecipe,
        25 => NodeType::ChefResource,
        26 => NodeType::ChefAttribute,
        27 => NodeType::ChefTemplate,
        28 => NodeType::ChefCustomResource,
        29 => NodeType::PuppetModule,
        30 => NodeType::PuppetClass,
        31 => NodeType::PuppetDefinedType,
        32 => NodeType::PuppetResource,
        33 => NodeType::PuppetVariable,
        34 => NodeType::PuppetFact,
        35 => NodeType::Annotation,
        // Retired KantraRuleset (36) / KantraRule (37) — reserved slots; PuppetNode stays 38.
        36 | 37 => {
            return Err(Error::SerdeError(format!(
                "retired node type code {v} (former KantraRuleset/KantraRule)"
            )));
        }
        38 => NodeType::PuppetNode,
        _ => return Err(Error::SerdeError(format!("unknown node type code {v}"))),
    })
}

fn bincode_err(e: bincode::Error) -> Error {
    Error::SerdeError(format!("columnar snapshot: {e}"))
}

pub(crate) fn edge_digest_bytes(edge: &Edge) -> Result<Vec<u8>> {
    bincode::serialize(&edge.for_columnar_digest()).map_err(bincode_err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn append_node_columnar(
    node: &Node,
    hasher: &mut blake3::Hasher,
    strings: &mut StringPool,
    extensions_blob: &mut Vec<u8>,
    name_index: &mut HashMap<String, Vec<Uuid>>,
    type_index: &mut HashMap<NodeType, Vec<Uuid>>,
    node_rows: &mut Vec<NodeRow>,
    scratch: &mut Vec<u8>,
) -> Result<()> {
    scratch.clear();
    bincode::serialize_into(&mut *scratch, node).map_err(bincode_err)?;
    append_node_columnar_prehashed(
        node,
        scratch,
        hasher,
        strings,
        extensions_blob,
        name_index,
        type_index,
        node_rows,
        None,
    )
}

pub(crate) fn encode_node_extension(node: &Node) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(128);
    let extension = NodeExtensionRef::from_node(node);
    bincode::serialize_into(&mut buf, &extension).map_err(bincode_err)?;
    Ok(buf)
}

/// Hash pre-serialized node bytes (must match `bincode::serialize(node)`) then encode columns.
///
/// When `extension_bytes` is `Some`, the cold extension blob is copied verbatim instead of
/// re-serializing from `node` fields (compaction pass-through).
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_node_columnar_prehashed<S: std::hash::BuildHasher>(
    node: &Node,
    node_bytes: &[u8],
    hasher: &mut blake3::Hasher,
    strings: &mut StringPool,
    extensions_blob: &mut Vec<u8>,
    name_index: &mut HashMap<String, Vec<Uuid>, S>,
    type_index: &mut HashMap<NodeType, Vec<Uuid>>,
    node_rows: &mut Vec<NodeRow>,
    extension_bytes: Option<&[u8]>,
) -> Result<()> {
    hasher.update(node_bytes);

    let name_off = strings.intern(&node.name);
    let file_path_off = strings.intern_opt(node.file_path.as_deref());
    let signature_off = strings.intern_opt(node.signature.as_deref());
    let extension_off = extensions_blob.len() as u32;
    let extension_len = match extension_bytes {
        Some(bytes) => {
            extensions_blob.extend_from_slice(bytes);
            bytes.len() as u32
        }
        None => {
            let start = extensions_blob.len();
            let extension = NodeExtensionRef::from_node(node);
            bincode::serialize_into(&mut *extensions_blob, &extension).map_err(bincode_err)?;
            (extensions_blob.len() - start) as u32
        }
    };

    node_rows.push(node_to_row(
        node,
        name_off,
        file_path_off,
        signature_off,
        extension_off,
        extension_len,
    ));

    if let Some(bucket) = name_index.get_mut(node.name.as_str()) {
        bucket.push(node.id);
    } else {
        name_index.insert(node.name.to_string(), vec![node.id]);
    }
    if matches!(node.node_type, NodeType::Import | NodeType::Module)
        && let Some(qualified) = node
            .qualified_name
            .as_deref()
            .filter(|q| *q != node.name.as_str())
    {
        if let Some(bucket) = name_index.get_mut(qualified) {
            bucket.push(node.id);
        } else {
            name_index.insert(qualified.to_owned(), vec![node.id]);
        }
    }
    type_index.entry(node.node_type).or_default().push(node.id);
    Ok(())
}

fn node_to_row(
    node: &Node,
    name_off: StrRef,
    file_path_off: StrRef,
    signature_off: StrRef,
    extension_off: u32,
    extension_len: u32,
) -> NodeRow {
    let name_rel_offset = node.name_rel_offset.unwrap_or(NodeRow::NAME_REL_NONE);
    let start_byte = node.start_byte.unwrap_or(NodeRow::START_BYTE_NONE);
    let declaration_bit = u16::from(node.get_property("callable_role") == Some("declaration"));
    NodeRow {
        id: *node.id.as_bytes(),
        node_type: node_type_to_u16(node.node_type)
            | (declaration_bit << 12)
            | ((node.visibility as u16) << NODE_VISIBILITY_SHIFT),
        name_rel_offset,
        name_off: name_off.off,
        name_len: name_off.len,
        file_path_off: file_path_off.off,
        file_path_len: file_path_off.len,
        signature_off: signature_off.off,
        signature_len: signature_off.len,
        start_line: node.start_line.unwrap_or(0) as u32,
        end_line: node.end_line.unwrap_or(0) as u32,
        extension_off,
        extension_len,
        start_byte,
    }
}

fn extend_u32_le_slice(buf: &mut Vec<u8>, slice: &[u32]) {
    #[cfg(target_endian = "little")]
    {
        // SAFETY: `u32` has no uninitialized padding bytes and native LE matches wire LE.
        let bytes =
            unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, slice.len() * 4) };
        buf.extend_from_slice(bytes);
    }
    #[cfg(not(target_endian = "little"))]
    {
        buf.reserve(slice.len() * 4);
        for &v in slice {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_columnar_assembled_csr<S: std::hash::BuildHasher>(
    path: &Path,
    node_rows: &[NodeRow],
    csr: &CodeGraphCsr,
    sparse_pads: &[(u32, [u8; 7])],
    strings: &StringPool,
    extensions_blob: &[u8],
    name_index: &HashMap<String, Vec<Uuid>, S>,
    type_index: &HashMap<NodeType, Vec<Uuid>>,
    content_digest: &str,
) -> Result<()> {
    write_columnar_assembled_csr_with_schema(
        path,
        crate::schema::GRAPH_SCHEMA_VERSION,
        node_rows,
        csr,
        sparse_pads,
        strings,
        extensions_blob,
        name_index,
        type_index,
        content_digest,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_columnar_assembled_csr_with_schema<S: std::hash::BuildHasher>(
    path: &Path,
    schema_version: u32,
    node_rows: &[NodeRow],
    csr: &CodeGraphCsr,
    sparse_pads: &[(u32, [u8; 7])],
    strings: &StringPool,
    extensions_blob: &[u8],
    name_index: &HashMap<String, Vec<Uuid>, S>,
    type_index: &HashMap<NodeType, Vec<Uuid>>,
    content_digest: &str,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let name_index_bytes = bincode::serialize(name_index).map_err(bincode_err)?;
    let type_index_bytes = bincode::serialize(type_index).map_err(bincode_err)?;

    let node_count = node_rows.len();
    let edge_count = csr.edge_count();
    debug_assert_eq!(csr.node_count(), node_count);

    let raw_after_indexes =
        HEADER_SIZE as u64 + 8 + name_index_bytes.len() as u64 + 8 + type_index_bytes.len() as u64;
    // Align `offset_nodes` to 8 bytes so `offset_edges` (`offset_nodes + 64 * N`) is also
    // 8-byte aligned for zero-copy `&[u32]` CSR slice borrows from `Mmap`.
    let offset_nodes = align8_u64(raw_after_indexes);
    let pre_nodes_pad = (offset_nodes - raw_after_indexes) as usize;
    let offset_edges = offset_nodes + (node_count * NODE_ROW_SIZE) as u64;

    let csr_unaligned_bytes = (node_count + 1) * 4 * 2 + edge_count * 4 * 2 + edge_count * 2;
    let csr_aligned_bytes = align4(csr_unaligned_bytes);
    let csr_pad = csr_aligned_bytes - csr_unaligned_bytes;
    let csr_total_bytes = csr_aligned_bytes + 4 + sparse_pads.len() * SPARSE_EDGE_PAD_SIZE;

    let offset_strings = offset_edges + csr_total_bytes as u64;
    let offset_strings_len = strings.bytes.len() as u64;
    let offset_extensions = offset_strings + offset_strings_len;

    let total_bytes = offset_extensions as usize + extensions_blob.len();

    let mut digest_bytes = [0u8; 64];
    let digest_src = content_digest.as_bytes();
    let copy_len = digest_src.len().min(64);
    digest_bytes[..copy_len].copy_from_slice(&digest_src[..copy_len]);

    let mut file = Vec::with_capacity(total_bytes);
    file.extend_from_slice(&SNAPSHOT_MAGIC);
    file.extend_from_slice(&COLUMNAR_SNAPSHOT_VERSION.to_le_bytes());
    file.extend_from_slice(&schema_version.to_le_bytes());
    file.extend_from_slice(&(node_count as u64).to_le_bytes());
    file.extend_from_slice(&(edge_count as u64).to_le_bytes());
    file.extend_from_slice(&digest_bytes);
    file.extend_from_slice(&offset_nodes.to_le_bytes());
    file.extend_from_slice(&offset_edges.to_le_bytes());
    file.extend_from_slice(&offset_strings.to_le_bytes());
    file.extend_from_slice(&offset_strings_len.to_le_bytes());
    file.extend_from_slice(&[0u8; 4]);
    file.extend_from_slice(&offset_extensions.to_le_bytes());
    debug_assert_eq!(file.len(), HEADER_SIZE);

    file.extend_from_slice(&(name_index_bytes.len() as u64).to_le_bytes());
    file.extend_from_slice(&name_index_bytes);
    file.extend_from_slice(&(type_index_bytes.len() as u64).to_le_bytes());
    file.extend_from_slice(&type_index_bytes);
    if pre_nodes_pad > 0 {
        file.extend_from_slice(&[0u8; 8][..pre_nodes_pad]);
    }
    debug_assert_eq!(file.len() as u64, offset_nodes);

    for row in node_rows {
        file.extend_from_slice(&encode_node_row(row));
    }
    debug_assert_eq!(file.len() as u64, offset_edges);

    extend_u32_le_slice(&mut file, csr.row_ptr());
    extend_u32_le_slice(&mut file, csr.in_row_ptr());
    extend_u32_le_slice(&mut file, csr.targets());
    extend_u32_le_slice(&mut file, csr.in_targets());
    file.extend_from_slice(csr.edge_types());
    file.extend_from_slice(csr.in_edge_types());
    if csr_pad > 0 {
        file.extend_from_slice(&[0u8; 4][..csr_pad]);
    }
    file.extend_from_slice(&(sparse_pads.len() as u32).to_le_bytes());
    for &(out_edge_idx, pad) in sparse_pads {
        file.extend_from_slice(&out_edge_idx.to_le_bytes());
        file.extend_from_slice(&pad);
        file.push(0u8);
    }
    debug_assert_eq!(file.len() as u64, offset_strings);

    file.extend_from_slice(&strings.bytes);
    file.extend_from_slice(extensions_blob);
    debug_assert_eq!(file.len(), total_bytes);

    std::fs::write(path, file)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_columnar_assembled(
    path: &Path,
    node_rows: &[NodeRow],
    edge_rows: &[EdgeRow],
    strings: &StringPool,
    extensions_blob: &[u8],
    name_index: &HashMap<String, Vec<Uuid>>,
    type_index: &HashMap<NodeType, Vec<Uuid>>,
    content_digest: &str,
) -> Result<()> {
    let mut indexed_edges = Vec::with_capacity(edge_rows.len());
    let mut cached_from: Option<([u8; 16], u32)> = None;
    for row in edge_rows {
        let src = match cached_from {
            Some((prev, idx)) if prev == row.from => idx,
            _ => {
                let Some(idx) = find_node_row_index(node_rows, &row.from) else {
                    continue;
                };
                cached_from = Some((row.from, idx));
                idx
            }
        };
        let Some(dst) = find_node_row_index(node_rows, &row.to) else {
            continue;
        };
        indexed_edges.push((src, dst, row.edge_type, row._pad));
    }
    let (csr, sparse_pads) =
        CodeGraphCsr::from_indexed_edges_with_pads(node_rows.len(), &indexed_edges);
    write_columnar_assembled_csr(
        path,
        node_rows,
        &csr,
        &sparse_pads,
        strings,
        extensions_blob,
        name_index,
        type_index,
        content_digest,
    )
}

/// Write a columnar snapshot from owned node/edge vectors (no [`MemoryBackend`]).
///
/// Digests match [`write_columnar_from_backend`]: nodes sorted by id; edges sorted by
/// `(from, to, type)`; BLAKE3 over bincode of each node then each edge.
///
/// Used by discover ingest to avoid dual residency of `GraphBuilder` Vecs + HashMap backend.
pub fn write_columnar_from_nodes_edges(
    mut nodes: Vec<Node>,
    mut edges: Vec<Edge>,
    path: &Path,
) -> Result<String> {
    nodes.sort_by_key(|n| n.id);
    nodes.dedup_by_key(|n| n.id);
    // Duplicates are merged below (pads folded with `merge_duplicate_edge_pad`), so
    // the result is independent of the order duplicates arrive in.
    edges.sort_unstable_by_key(|e| (e.from, e.to, edge_type_to_u8(e.edge_type)));

    let mut hasher = blake3::Hasher::new();
    let mut strings = StringPool::new();
    let mut node_rows = Vec::with_capacity(nodes.len());
    let mut extensions_blob = Vec::new();
    let mut name_index: HashMap<String, Vec<Uuid>> = HashMap::new();
    let mut type_index: HashMap<NodeType, Vec<Uuid>> = HashMap::new();
    let mut scratch = Vec::with_capacity(512);

    for node in &nodes {
        append_node_columnar(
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
    drop(nodes);

    let mut indexed_edges: Vec<(u32, u32, u8, [u8; 7])> = Vec::with_capacity(edges.len());
    let mut cached_from: Option<([u8; 16], u32)> = None;
    // Current `(from, to, edge_type)` group and whether its row was emitted (it is
    // not when an endpoint is missing; duplicates must then not touch `last`).
    let mut group: Option<(Uuid, Uuid, EdgeType)> = None;
    let mut group_emitted = false;
    for edge in &edges {
        let identity = (edge.from, edge.to, edge.edge_type);
        if group == Some(identity) {
            if group_emitted && let Some(last) = indexed_edges.last_mut() {
                merge_duplicate_edge_pad(&mut last.3, encode_edge_pad(edge));
            }
            continue;
        }
        group = Some(identity);
        group_emitted = false;
        let from_bytes = *edge.from.as_bytes();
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
        let Some(dst) = find_node_row_index(&node_rows, edge.to.as_bytes()) else {
            continue;
        };
        let bytes = edge_digest_bytes(edge)?;
        hasher.update(&bytes);
        indexed_edges.push((
            src,
            dst,
            edge_type_to_u8(edge.edge_type),
            encode_edge_pad(edge),
        ));
        group_emitted = true;
    }
    drop(edges);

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
    Ok(content_digest)
}

/// Write a columnar snapshot directly from a live [`MemoryBackend`].
///
/// Unlike [`PreparedGraphSnapshot::from_backend`], this does **not** allocate a second
/// full `Vec<Node>` / `Vec<Edge>` clone. Nodes/edges are encoded while holding backend
/// read locks. Returns a stable BLAKE3 hex digest (nodes sorted by id; edges sorted by
/// `(from, to, type)`).
pub fn write_columnar_from_backend(backend: &MemoryBackend, path: &Path) -> Result<String> {
    let mut ids = backend.all_node_ids()?;
    ids.sort_unstable();

    let mut hasher = blake3::Hasher::new();
    let mut strings = StringPool::new();
    let mut node_rows = Vec::with_capacity(ids.len());
    let mut extensions_blob = Vec::new();
    let mut name_index: HashMap<String, Vec<Uuid>> = HashMap::new();
    let mut type_index: HashMap<NodeType, Vec<Uuid>> = HashMap::new();
    let mut scratch = Vec::with_capacity(512);

    backend.for_each_node_by_ids(&ids, |node| {
        append_node_columnar(
            node,
            &mut hasher,
            &mut strings,
            &mut extensions_blob,
            &mut name_index,
            &mut type_index,
            &mut node_rows,
            &mut scratch,
        )?;
        Ok(())
    })?;

    let mut edge_meta: Vec<(Uuid, Uuid, EdgeType, [u8; 7])> =
        Vec::with_capacity(backend.edge_count());
    backend.for_each_edge(|edge| {
        edge_meta.push((edge.from, edge.to, edge.edge_type, encode_edge_pad(edge)));
    })?;
    edge_meta.sort_by_key(|a| (a.0, a.1, edge_type_to_u8(a.2), a.3));
    edge_meta.dedup_by(|dup, kept| {
        let same = dup.0 == kept.0 && dup.1 == kept.1 && dup.2 == kept.2;
        if same {
            merge_duplicate_edge_pad(&mut kept.3, dup.3);
        }
        same
    });

    let mut indexed_edges: Vec<(u32, u32, u8, [u8; 7])> = Vec::with_capacity(edge_meta.len());
    let mut cached_from: Option<([u8; 16], u32)> = None;
    for (from, to, edge_type, pad) in &edge_meta {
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
        let canonical = Edge::new(*from, *to, *edge_type);
        hasher.update(&edge_digest_bytes(&canonical)?);
        indexed_edges.push((src, dst, edge_type_to_u8(*edge_type), *pad));
    }
    drop(edge_meta);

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
    Ok(content_digest)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::GraphBackend;
    use crate::schema::{EdgeType, NodeType};
    use crate::snapshot::PreparedGraphSnapshot;
    use tempfile::TempDir;

    #[test]
    fn columnar_round_trip_and_open_without_full_materialize() {
        let mut backend = crate::backend::MemoryBackend::new();
        let n = Node::new(NodeType::Function, "main").with_file_path("main.rs");
        let id = n.id;
        backend.insert_node(n).unwrap();
        backend
            .insert_edge(Edge::new(id, id, EdgeType::Calls))
            .unwrap();

        let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("graph.snapshot.bin");
        prepared.write_columnar_to_path(&path).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.node_count(), 1);
        assert_eq!(col.edge_count(), 1);
        assert_eq!(col.content_digest(), prepared.content_digest);
        assert!(col.name_index().unwrap().contains_key("main"));
        assert_eq!(col.find_nodes_by_name("main").unwrap().len(), 1);

        let loaded = col.to_prepared().unwrap();
        assert_eq!(loaded.nodes[0].name, "main");
    }

    #[test]
    fn columnar_name_index_lookup_without_prepared() {
        let mut backend = crate::backend::MemoryBackend::new();
        let n = Node::new(NodeType::Function, "lookup_me");
        backend.insert_node(n).unwrap();
        let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("graph.snapshot.bin");
        prepared.write_columnar_to_path(&path).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.find_nodes_by_name("lookup_me").unwrap().len(), 1);
        assert!(!col.name_index().unwrap().is_empty());
    }

    #[test]
    fn write_columnar_from_backend_stable_digest_no_prepared_clone() {
        let mut backend = crate::backend::MemoryBackend::new();
        let a = Node::new(NodeType::Function, "a");
        let b = Node::new(NodeType::Function, "b");
        let a_id = a.id;
        let b_id = b.id;
        backend.insert_node(a).unwrap();
        backend.insert_node(b).unwrap();
        backend
            .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
            .unwrap();

        let tmp = TempDir::new().unwrap();
        let path1 = tmp.path().join("g1.bin");
        let path2 = tmp.path().join("g2.bin");
        let d1 = write_columnar_from_backend(&backend, &path1).unwrap();
        let d2 = write_columnar_from_backend(&backend, &path2).unwrap();
        assert_eq!(d1, d2);
        assert_eq!(d1.len(), 64); // blake3 hex

        let file = std::fs::File::open(&path1).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.content_digest(), d1);
        assert_eq!(col.node_count(), 2);
        assert_eq!(col.edge_count(), 1);
    }

    #[test]
    fn write_columnar_from_nodes_edges_matches_backend_digest() {
        let a = Node::new(NodeType::Function, "a");
        let b = Node::new(NodeType::Function, "b");
        let a_id = a.id;
        let b_id = b.id;
        let edge = Edge::new(a_id, b_id, EdgeType::Calls);

        let mut backend = crate::backend::MemoryBackend::new();
        backend.insert_node(a.clone()).unwrap();
        backend.insert_node(b.clone()).unwrap();
        backend.insert_edge(edge.clone()).unwrap();

        let tmp = TempDir::new().unwrap();
        let path_backend = tmp.path().join("backend.bin");
        let path_vecs = tmp.path().join("vecs.bin");
        let d_backend = write_columnar_from_backend(&backend, &path_backend).unwrap();
        let d_vecs = write_columnar_from_nodes_edges(vec![b, a], vec![edge], &path_vecs).unwrap();
        assert_eq!(d_backend, d_vecs);

        let open = |path: &std::path::Path| {
            let file = std::fs::File::open(path).unwrap();
            // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
            let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
            ColumnarGraphMmap::open(mmap).unwrap()
        };
        let col_b = open(&path_backend);
        let col_v = open(&path_vecs);
        assert_eq!(col_b.node_count(), col_v.node_count());
        assert_eq!(col_b.edge_count(), col_v.edge_count());
        assert_eq!(col_b.content_digest(), col_v.content_digest());
    }

    #[test]
    fn edge_properties_do_not_affect_columnar_digest() {
        let a = Node::new(NodeType::Function, "a");
        let b = Node::new(NodeType::Function, "b");
        let a_id = a.id;
        let b_id = b.id;
        let plain = Edge::new(a_id, b_id, EdgeType::Calls);
        let rich = Edge::new(a_id, b_id, EdgeType::Calls)
            .with_property("call_site_line".into(), "42".into());

        let tmp = TempDir::new().unwrap();
        let d_plain = write_columnar_from_nodes_edges(
            vec![a.clone(), b.clone()],
            vec![plain],
            &tmp.path().join("p.bin"),
        )
        .unwrap();
        let d_rich =
            write_columnar_from_nodes_edges(vec![a, b], vec![rich], &tmp.path().join("r.bin"))
                .unwrap();
        assert_eq!(d_plain, d_rich);
    }

    #[test]
    fn rematerialize_round_trip_matches_header_digest() {
        let a = Node::new(NodeType::Function, "a")
            .with_file_path("a.rs")
            .with_qualified_name("mod::a");
        let b = Node::new(NodeType::Function, "b").with_file_path("b.rs");
        let a_id = a.id;
        let b_id = b.id;
        let e1 = Edge::new(a_id, b_id, EdgeType::Calls)
            .with_property("call_site_line".into(), "10".into());
        let e2 = Edge::new(b_id, a_id, EdgeType::Calls);

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("g.bin");
        let written = write_columnar_from_nodes_edges(vec![a, b], vec![e1, e2], &path).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();

        let mut nodes: Vec<Node> = (0..col.node_count())
            .map(|i| col.materialize_node_at(i).unwrap())
            .collect();
        nodes.sort_by_key(|n| n.id);

        let mut hasher = blake3::Hasher::new();
        for node in &nodes {
            hasher.update(&bincode::serialize(node).unwrap());
        }

        let mut edges: Vec<Edge> = Vec::new();
        col.for_each_edge(|from, to, edge_type| {
            edges.push(Edge::new(from, to, edge_type));
            Ok(())
        })
        .unwrap();
        edges.sort_by(|a, b| {
            (a.from, a.to, edge_type_to_u8(a.edge_type)).cmp(&(
                b.from,
                b.to,
                edge_type_to_u8(b.edge_type),
            ))
        });
        for edge in &edges {
            hasher.update(&bincode::serialize(&edge.for_columnar_digest()).unwrap());
        }

        let recomputed = hasher.finalize().to_hex().to_string();
        assert_eq!(recomputed, written);
        assert_eq!(recomputed, col.content_digest());
    }

    #[test]
    fn annotation_and_permits_columnar_round_trip() {
        use crate::csr::edge_type_to_u8;
        use memmap2::Mmap;
        use std::sync::Arc;
        use tempfile::TempDir;

        let ann =
            Node::new(NodeType::Annotation, "AddOnStartup").with_file_path("AddOnStartup.java");
        let method = Node::new(NodeType::Function, "bar").with_file_path("Foo.java");
        let sealed = Node::new(NodeType::Class, "Shape").with_file_path("Shape.java");
        let circle = Node::new(NodeType::Class, "Circle").with_file_path("Circle.java");
        let ann_id = ann.id;
        let method_id = method.id;
        let sealed_id = sealed.id;
        let circle_id = circle.id;
        let annotated = Edge::new(method_id, ann_id, EdgeType::AnnotatedWith);
        let permits = Edge::new(sealed_id, circle_id, EdgeType::Permits);

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("ann.bin");
        write_columnar_from_nodes_edges(
            vec![ann, method, sealed, circle],
            vec![annotated, permits],
            &path,
        )
        .unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let types: Vec<_> = (0..col.node_count())
            .map(|i| col.materialize_node_at(i).unwrap().node_type)
            .collect();
        assert!(types.contains(&NodeType::Annotation));

        let mut edges = Vec::new();
        col.for_each_edge(|_f, _t, et| {
            edges.push(et);
            Ok(())
        })
        .unwrap();
        assert!(edges.contains(&EdgeType::AnnotatedWith));
        assert!(edges.contains(&EdgeType::Permits));
        assert_eq!(edge_type_to_u8(EdgeType::AnnotatedWith), 28);
        assert_eq!(edge_type_to_u8(EdgeType::Permits), 29);
        assert_eq!(edge_type_to_u8(EdgeType::ExposesRoute), 32);
        assert_eq!(edge_type_to_u8(EdgeType::Injects), 33);
        assert_eq!(edge_type_to_u8(EdgeType::CoChangesWith), 47);
        assert_eq!(node_type_to_u16(NodeType::Annotation), 35);
        assert_eq!(node_type_to_u16(NodeType::PuppetNode), 38);
        assert!(node_type_from_u16(36).is_err());
        assert!(node_type_from_u16(37).is_err());
        assert!(edge_type_from_u8(30).is_err());
        assert_eq!(edge_type_to_u8(EdgeType::Overrides), 31);
    }

    #[test]
    #[ignore = "manual: timing comparison for columnar open vs hydrate"]
    fn columnar_open_vs_hydrate_timing() {
        let mut backend = crate::backend::MemoryBackend::new();
        for i in 0..1000 {
            backend
                .insert_node(Node::new(NodeType::Function, format!("fn{i}")))
                .unwrap();
        }
        let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("graph.snapshot.bin");
        prepared.write_columnar_to_path(&path).unwrap();

        let open_start = std::time::Instant::now();
        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let open_elapsed = open_start.elapsed();

        let hydrate_start = std::time::Instant::now();
        let _backend = col.to_prepared().unwrap().hydrate_backend().unwrap();
        let hydrate_elapsed = hydrate_start.elapsed();

        eprintln!(
            "columnar open: {:?}, full hydrate: {:?} (nodes={})",
            open_elapsed,
            hydrate_elapsed,
            col.node_count()
        );
        assert!(open_elapsed <= hydrate_elapsed);
    }

    #[test]
    fn string_pool_deduplicates_identical_strings() {
        let mut pool = StringPool::new();
        let a = pool.intern("src/main.rs");
        let b = pool.intern("src/main.rs");
        assert_eq!(a.off, b.off);
        assert_eq!(a.len, b.len);
        assert!(pool.bytes.len() < "src/main.rs".len() * 2);
    }

    #[test]
    fn read_node_row_rejects_out_of_range() {
        let mmap = vec![0u8; 32];
        assert!(read_node_row(&mmap, 0, 0).is_err());
    }

    /// Pre-#93 writers emitted `HashMap` property pairs in arbitrary order.
    /// Build a current-schema extension blob with reverse-lex key order (not
    /// `BTreeMap` order) to stand in for those on-disk bytes.
    fn legacy_unsorted_metric_extension_bytes() -> Vec<u8> {
        use serde::ser::SerializeMap;
        use serde::{Serialize, Serializer};

        struct UnsortedProps(&'static [(&'static str, &'static str)]);

        impl Serialize for UnsortedProps {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(self.0.len()))?;
                for &(k, v) in self.0 {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }

        #[derive(Serialize)]
        struct LegacyUnsortedExtension {
            qualified_name: Option<String>,
            return_type: Option<String>,
            code_hash: Option<String>,
            token_bloom: Option<[u64; 4]>,
            parameters: Vec<crate::schema::GraphParameter>,
            properties: UnsortedProps,
            labels: Vec<String>,
        }

        // Sorted order would be: cognitive, cyclomatic, loc, nesting_depth.
        // Emit the reverse so the blob cannot match a post-fix BTreeMap encode.
        let ext = LegacyUnsortedExtension {
            qualified_name: None,
            return_type: None,
            code_hash: None,
            token_bloom: None,
            parameters: Vec::new(),
            properties: UnsortedProps(&[
                ("nesting_depth", "4"),
                ("loc", "3"),
                ("cyclomatic", "1"),
                ("cognitive", "2"),
            ]),
            labels: Vec::new(),
        };
        bincode::serialize(&ext).expect("serialize legacy unsorted extension")
    }

    #[test]
    fn legacy_unsorted_extension_properties_decode_and_materialize() {
        let legacy_bytes = legacy_unsorted_metric_extension_bytes();

        // Golden pin: reverse-lex metric properties on an otherwise-empty
        // NodeExtension (current schema with `token_bloom`). Stand-in for a
        // pre-#93 HashMap iteration order. Layout (bincode):
        //   4× Option::None (1 byte each) + empty parameters (u64 len 0)
        //   + map{nesting_depth,loc,cyclomatic,cognitive} + empty labels.
        const GOLDEN_HEX: &str = "00000000000000000000000004000000000000000d000000000000006e657374696e675f646570746801000000000000003403000000000000006c6f630100000000000000330a000000000000006379636c6f6d617469630100000000000000310900000000000000636f676e69746976650100000000000000320000000000000000";
        let golden: Vec<u8> = (0..GOLDEN_HEX.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&GOLDEN_HEX[i..i + 2], 16).expect("hex"))
            .collect();
        assert_eq!(
            legacy_bytes, golden,
            "legacy unsorted extension bytes drifted; update GOLDEN_HEX if intentional"
        );

        let decoded = decode_node_extension(&legacy_bytes, 2).expect("decode legacy extension");
        assert_eq!(
            decoded.properties.get("cyclomatic").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            decoded.properties.get("cognitive").map(String::as_str),
            Some("2")
        );
        assert_eq!(decoded.properties.get("loc").map(String::as_str), Some("3"));
        assert_eq!(
            decoded.properties.get("nesting_depth").map(String::as_str),
            Some("4")
        );

        // Rewriting with BTreeMap yields sorted keys — different bytes, same props.
        let rewritten = bincode::serialize(&decoded).expect("re-serialize");
        assert_ne!(rewritten, legacy_bytes);
        let redecoded = decode_node_extension(&rewritten, 3).expect("decode rewritten");
        assert_eq!(
            redecoded.properties.to_hashmap(),
            decoded.properties.to_hashmap()
        );

        // Full path: inject legacy extension bytes into a columnar snapshot and materialize.
        let node = Node::new(NodeType::Function, "legacy_fn").with_file_path("legacy.rs");
        let node_bytes = bincode::serialize(&node).expect("node bytes");
        let mut hasher = blake3::Hasher::new();
        let mut strings = StringPool::new();
        let mut extensions_blob = Vec::new();
        let mut name_index = HashMap::new();
        let mut type_index = HashMap::new();
        let mut node_rows = Vec::new();
        append_node_columnar_prehashed(
            &node,
            &node_bytes,
            &mut hasher,
            &mut strings,
            &mut extensions_blob,
            &mut name_index,
            &mut type_index,
            &mut node_rows,
            Some(&legacy_bytes),
        )
        .expect("append with legacy extension");
        let digest = hasher.finalize().to_hex().to_string();

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("legacy.bin");
        write_columnar_assembled(
            &path,
            &node_rows,
            &[],
            &strings,
            &extensions_blob,
            &name_index,
            &type_index,
            &digest,
        )
        .expect("write snapshot");
        let mut legacy_snapshot = std::fs::read(&path).unwrap();
        legacy_snapshot[4..8].copy_from_slice(&2_u32.to_le_bytes());
        std::fs::write(&path, legacy_snapshot).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        let materialized = col.materialize_node_at(0).expect("materialize");
        assert_eq!(materialized.get_property("cyclomatic"), Some("1"));
        assert_eq!(materialized.get_property("cognitive"), Some("2"));
        assert_eq!(materialized.get_property("loc"), Some("3"));
        assert_eq!(materialized.get_property("nesting_depth"), Some("4"));
    }

    #[test]
    fn write_columnar_stable_digest_with_multi_property_nodes() {
        let mk_nodes = || {
            (0..20)
                .map(|i| {
                    Node::new(NodeType::Function, format!("fn_{i}"))
                        .with_file_path("src/lib.rs")
                        .with_property("cyclomatic".into(), (i % 5).to_string())
                        .with_property("cognitive".into(), (i % 3).to_string())
                        .with_property("loc".into(), (i * 10).to_string())
                        .with_property("nesting_depth".into(), "1".into())
                })
                .collect::<Vec<_>>()
        };

        let tmp = TempDir::new().unwrap();
        let p1 = tmp.path().join("s1.bin");
        let p2 = tmp.path().join("s2.bin");

        let d1 = write_columnar_from_nodes_edges(mk_nodes(), vec![], &p1).unwrap();
        let d2 = write_columnar_from_nodes_edges(mk_nodes(), vec![], &p2).unwrap();
        assert_eq!(
            d1, d2,
            "content_digest must match across runs for nodes with properties"
        );

        // Name/type indexes are still HashMaps on the wire, so full-file bytes
        // are not guaranteed identical — only the content digest is.
        let open = |path: &std::path::Path| {
            let file = std::fs::File::open(path).unwrap();
            // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
            let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
            ColumnarGraphMmap::open(mmap).unwrap()
        };
        let c1 = open(&p1);
        let c2 = open(&p2);
        assert_eq!(c1.node_count(), c2.node_count());
        for i in 0..c1.node_count() {
            let d_a = crate::stable_key::node_row_ref(&c1, i)
                .unwrap()
                .extension_digest;
            let d_b = crate::stable_key::node_row_ref(&c2, i)
                .unwrap()
                .extension_digest;
            assert_eq!(d_a, d_b, "extension_digest mismatch at node {i}");
        }
    }

    #[test]
    fn write_columnar_backend_and_nodes_edges_match_with_properties() {
        let n = Node::new(NodeType::Function, "compute")
            .with_file_path("main.rs")
            .with_property("loc".into(), "50".into())
            .with_property("cyclomatic".into(), "4".into())
            .with_property("cognitive".into(), "2".into())
            .with_property("nesting_depth".into(), "1".into());

        let mut backend = crate::backend::MemoryBackend::new();
        backend.insert_node(n.clone()).unwrap();

        let tmp = TempDir::new().unwrap();
        let d_backend =
            write_columnar_from_backend(&backend, &tmp.path().join("backend.bin")).unwrap();
        let d_vecs =
            write_columnar_from_nodes_edges(vec![n], vec![], &tmp.path().join("vecs.bin")).unwrap();
        assert_eq!(
            d_backend, d_vecs,
            "Backend and Vecs ingest must produce matching digests with properties"
        );
    }

    #[test]
    fn rematerialize_round_trip_stable_with_multi_property_nodes() {
        let a = Node::new(NodeType::Function, "a")
            .with_file_path("a.rs")
            .with_property("cyclomatic".into(), "3".into())
            .with_property("cognitive".into(), "2".into())
            .with_property("loc".into(), "40".into())
            .with_property("nesting_depth".into(), "1".into());
        let b = Node::new(NodeType::Function, "b")
            .with_file_path("b.rs")
            .with_property("cyclomatic".into(), "1".into())
            .with_property("cognitive".into(), "1".into())
            .with_property("loc".into(), "10".into())
            .with_property("nesting_depth".into(), "0".into());

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("g.bin");
        let written = write_columnar_from_nodes_edges(vec![a, b], vec![], &path).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();

        let mut nodes: Vec<Node> = (0..col.node_count())
            .map(|i| col.materialize_node_at(i).unwrap())
            .collect();
        nodes.sort_by_key(|n| n.id);

        let rewritten_path = tmp.path().join("g2.bin");
        let rewritten = write_columnar_from_nodes_edges(nodes, vec![], &rewritten_path).unwrap();
        assert_eq!(
            written, rewritten,
            "rematerialize + rewrite must preserve content_digest when properties are present"
        );
    }

    #[test]
    fn deserialize_legacy_hashmap_extension_properties() {
        #[derive(Serialize)]
        struct LegacyNodeExtension {
            qualified_name: Option<String>,
            return_type: Option<String>,
            code_hash: Option<String>,
            token_bloom: Option<[u64; 4]>,
            parameters: Vec<crate::schema::GraphParameter>,
            properties: HashMap<String, String>,
            labels: Vec<String>,
        }

        let mut map = HashMap::new();
        map.insert("loc".into(), "42".into());
        map.insert("cyclomatic".into(), "3".into());

        let legacy = LegacyNodeExtension {
            qualified_name: None,
            return_type: None,
            code_hash: None,
            token_bloom: None,
            parameters: Vec::new(),
            properties: map,
            labels: Vec::new(),
        };
        let legacy_bytes = bincode::serialize(&legacy).unwrap();
        let ext = decode_node_extension(&legacy_bytes, 2).expect("must decode legacy map bytes");
        assert_eq!(ext.properties.get("loc").map(String::as_str), Some("42"));
        assert_eq!(
            ext.properties.get("cyclomatic").map(String::as_str),
            Some("3")
        );
    }

    #[test]
    fn legacy_span_extension_preserves_spans_when_upgraded_with_identity_prefix() {
        let legacy = NodeExtensionV2WithSpans {
            qualified_name: Some("demo.Library.quote".into()),
            decl_byte_len: 80,
            name_span_overflow: (70_000, 5),
            name_token_len: 5,
            ..Default::default()
        };
        let bytes = bincode::serialize(&legacy).unwrap();
        let decoded = decode_node_extension(&bytes, 2).unwrap();
        assert_eq!(decoded.identity_discriminator, None);
        assert_eq!(decoded.qualified_name, legacy.qualified_name);
        assert_eq!(decoded.end_byte_for(Some(100)), Some(180));
        assert_eq!(decoded.overflow_opt(), Some((70_000, 5)));
        assert_eq!(decoded.token_len_opt(), Some(5));

        let mut upgraded = decoded;
        upgraded.identity_discriminator = Some("(int)".into());
        let bytes = bincode::serialize(&upgraded).unwrap();
        let mut offset = 0;
        assert_eq!(
            borrowed_optional_string(&bytes, &mut offset).unwrap(),
            Some("demo.Library.quote")
        );
        assert_eq!(
            borrowed_optional_string(&bytes, &mut offset).unwrap(),
            Some("(int)")
        );
        let decoded = decode_node_extension(&bytes, COLUMNAR_SNAPSHOT_VERSION).unwrap();
        assert_eq!(decoded.identity_discriminator.as_deref(), Some("(int)"));
        assert_eq!(
            decode_extension_span_tail(Some(&bytes), Some(100)),
            (Some(180), Some((70_000, 5)), Some(5))
        );
    }

    #[test]
    fn decode_node_extension_handles_truncated_bytes_gracefully() {
        let corrupt_bytes = [0xFF, 0xFE, 0x00, 0x12];
        let result = decode_node_extension(&corrupt_bytes, 3);
        assert!(result.is_err(), "Must return Err on corrupt payload");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("node extension") || err.to_lowercase().contains("serde"),
            "expected serde-style error, got: {err}"
        );
    }

    #[test]
    fn decode_node_extension_handles_empty_slice_gracefully() {
        let result = decode_node_extension(&[], 3);
        assert!(result.is_err(), "empty slice must not panic");
    }

    #[test]
    fn v3_compactor_append_preserves_digest_with_zero_cold_ext_decodes() {
        use crate::graph_compactor::{DeltaSegment, GraphCompactor};

        let mut rich = Node::new(NodeType::Function, "overload")
            .with_file_path("/repo/src/sub/service.java")
            .with_qualified_name("pkg.Service.overload")
            .with_identity_discriminator("(int,java.lang.String)")
            .with_location(10, 42)
            .with_byte_spans(Some(100), Some(450), None, Some(8), Some((70_000, 8)))
            .with_property("cyclomatic".into(), "5".into())
            .with_property("parameter_identity".into(), "(int,String)".into())
            .with_label("method".into());
        rich.signature = Some(SharedStr::from("void overload(int x, String s)"));
        rich.return_type = Some(SharedStr::from("void"));
        rich.code_hash = Some(SharedStr::from("deadbeefcafe"));
        rich.token_bloom = Some([1, 2, 3, 4]);
        rich.parameters = vec![
            GraphParameter {
                name: "x".into(),
                param_type: Some("int".into()),
                default_value: None,
            },
            GraphParameter {
                name: "s".into(),
                param_type: Some("String".into()),
                default_value: Some("\"hi\"".into()),
            },
        ];
        let plain = Node::new(NodeType::File, "/repo/src/sub/service.java");

        let tmp = TempDir::new().unwrap();
        let base_path = tmp.path().join("base.bin");
        let expected_digest =
            write_columnar_from_nodes_edges(vec![rich, plain], vec![], &base_path).unwrap();

        let file = std::fs::File::open(&base_path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let base = ColumnarGraphMmap::open(mmap).unwrap();

        assert!(
            split_v3_extension_slices(base.extension_bytes_at(0).unwrap().unwrap()).is_some(),
            "v3 extension must take zero-decode fast slice path"
        );
        let out_path = tmp.path().join("compacted.bin");
        let scratch_dir = tmp.path().join("scratch");
        let stats = GraphCompactor::new(&base, DeltaSegment::default())
            .compact_to_path(&out_path, &scratch_dir)
            .unwrap();
        assert_eq!(stats.content_digest, expected_digest);

        // Also verify repo-relative multi-segment invalidation drops `/repo/src/sub/service.java`.
        let mut delta = DeltaSegment::new();
        delta.invalidate_file("src/sub/service.java");
        let out2 = tmp.path().join("compacted2.bin");
        let stats2 = GraphCompactor::new(&base, delta)
            .compact_to_path(&out2, &scratch_dir)
            .unwrap();
        assert_eq!(stats2.nodes_dropped, 2);
        assert_eq!(stats2.nodes_kept, 0);
    }

    #[test]
    fn v4_legacy_edge_row_snapshot_still_readable() {
        let mut a = Node::new(NodeType::Function, "alpha").with_file_path("a.rs");
        let mut b = Node::new(NodeType::Function, "beta").with_file_path("b.rs");
        if a.id > b.id {
            std::mem::swap(&mut a.id, &mut b.id);
        }
        let edge = Edge::new(a.id, b.id, EdgeType::Calls)
            .with_property("call_site_line".into(), "77".into());

        let mut hasher = blake3::Hasher::new();
        let mut strings = StringPool::new();
        let mut extensions_blob = Vec::new();
        let mut name_index = HashMap::new();
        let mut type_index = HashMap::new();
        let mut node_rows = Vec::new();
        let mut scratch = Vec::new();
        for node in [&a, &b] {
            append_node_columnar(
                node,
                &mut hasher,
                &mut strings,
                &mut extensions_blob,
                &mut name_index,
                &mut type_index,
                &mut node_rows,
                &mut scratch,
            )
            .unwrap();
        }
        hasher.update(&edge_digest_bytes(&edge).unwrap());
        let digest = hasher.finalize().to_hex().to_string();

        let edge_row = EdgeRow {
            from: *edge.from.as_bytes(),
            to: *edge.to.as_bytes(),
            edge_type: edge_type_to_u8(edge.edge_type),
            _pad: encode_edge_pad(&edge),
        };
        let name_index_bytes = bincode::serialize(&name_index).unwrap();
        let type_index_bytes = bincode::serialize(&type_index).unwrap();
        let offset_nodes = HEADER_SIZE as u64
            + 8
            + name_index_bytes.len() as u64
            + 8
            + type_index_bytes.len() as u64;
        let offset_edges = offset_nodes + (node_rows.len() * NODE_ROW_SIZE) as u64;
        let offset_strings = offset_edges + EDGE_ROW_SIZE as u64;
        let offset_strings_len = strings.bytes.len() as u64;
        let offset_extensions = offset_strings + offset_strings_len;

        let mut digest_bytes = [0u8; 64];
        digest_bytes[..digest.len()].copy_from_slice(digest.as_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&SNAPSHOT_MAGIC);
        raw.extend_from_slice(&4u32.to_le_bytes());
        raw.extend_from_slice(&crate::schema::GRAPH_SCHEMA_VERSION.to_le_bytes());
        raw.extend_from_slice(&2u64.to_le_bytes());
        raw.extend_from_slice(&1u64.to_le_bytes());
        raw.extend_from_slice(&digest_bytes);
        raw.extend_from_slice(&offset_nodes.to_le_bytes());
        raw.extend_from_slice(&offset_edges.to_le_bytes());
        raw.extend_from_slice(&offset_strings.to_le_bytes());
        raw.extend_from_slice(&offset_strings_len.to_le_bytes());
        raw.extend_from_slice(&[0u8; 4]);
        raw.extend_from_slice(&offset_extensions.to_le_bytes());
        raw.extend_from_slice(&(name_index_bytes.len() as u64).to_le_bytes());
        raw.extend_from_slice(&name_index_bytes);
        raw.extend_from_slice(&(type_index_bytes.len() as u64).to_le_bytes());
        raw.extend_from_slice(&type_index_bytes);
        for r in &node_rows {
            raw.extend_from_slice(&encode_node_row(r));
        }
        raw.extend_from_slice(&encode_edge_row(&edge_row));
        raw.extend_from_slice(&strings.bytes);
        raw.extend_from_slice(&extensions_blob);

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("v4.bin");
        std::fs::write(&path, raw).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.format_version(), 4);
        assert!(col.csr().is_none());
        assert_eq!(col.edge_at(0).unwrap(), (a.id, b.id, EdgeType::Calls));
        let prepared = col.to_prepared().unwrap();
        assert_eq!(
            prepared.edges[0]
                .properties
                .get("call_site_line")
                .map(String::as_str),
            Some("77")
        );
    }

    #[test]
    fn v5_csr_zero_copy_and_sparse_pad_round_trip() {
        let a = Node::new(NodeType::Function, "alpha").with_file_path("a.rs");
        let b = Node::new(NodeType::Function, "beta").with_file_path("b.rs");
        let f = Node::new(NodeType::File, "a.rs").with_file_path("a.rs");
        let call = Edge::new(a.id, b.id, EdgeType::Calls)
            .with_property("call_site_line".into(), "42".into());
        let cochange = Edge::new(f.id, a.id, EdgeType::CoChangesWith)
            .with_property("cochange_count".into(), "7".into())
            .with_property("jaccard".into(), "0.2500".into());

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("v5.bin");
        write_columnar_from_nodes_edges(
            vec![a.clone(), b.clone(), f.clone()],
            vec![call, cochange],
            &path,
        )
        .unwrap();

        let file = std::fs::File::open(&path).unwrap();
        // SAFETY: test file is read-only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        let col = ColumnarGraphMmap::open(mmap).unwrap();
        assert_eq!(col.format_version(), 5);
        let csr = col.csr().expect("v5 snapshot must expose zero-copy CSR");
        let a_idx = col.find_node_index(a.id).unwrap() as u32;
        let b_idx = col.find_node_index(b.id).unwrap() as u32;
        assert_eq!(csr.out_neighbors_of_type(a_idx, EdgeType::Calls), &[b_idx]);
        assert_eq!(csr.in_neighbors_of_type(b_idx, EdgeType::Calls), &[a_idx]);

        let prepared = col.to_prepared().unwrap();
        let restored_call = prepared
            .edges
            .iter()
            .find(|e| e.edge_type == EdgeType::Calls)
            .unwrap();
        assert_eq!(
            restored_call
                .properties
                .get("call_site_line")
                .map(String::as_str),
            Some("42")
        );
        let restored_cc = prepared
            .edges
            .iter()
            .find(|e| e.edge_type == EdgeType::CoChangesWith)
            .unwrap();
        assert_eq!(
            restored_cc
                .properties
                .get("cochange_count")
                .map(String::as_str),
            Some("7")
        );
        assert_eq!(
            restored_cc.properties.get("jaccard").map(String::as_str),
            Some("0.2500")
        );
    }
}
