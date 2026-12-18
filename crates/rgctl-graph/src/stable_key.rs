//! Stable node identity across snapshots with different UUID assignments.

use crate::columnar_snapshot::{ColumnarGraphMmap, optional_string_at, string_at};
use crate::normalize_path_str;
use crate::schema::NodeType;
use rgctl_error::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use uuid::{Uuid, uuid};

/// UUID v5 namespace for deterministic graph node IDs (`rgctl:stable-node-key`).
pub const NAMESPACE_RGCTL: Uuid = uuid!("f47ac10b-58cc-4372-a567-0e02b2c3d479");

/// Per-snapshot mmap string-pool offsets for a node row (not comparable across snapshots).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmapNodeKey {
    /// Columnar node type discriminator.
    pub node_type: u16,
    /// Byte offset of the node name in the string pool.
    pub name_off: u32,
    /// Byte length of the node name in the string pool.
    pub name_len: u32,
    /// Byte offset of the file path in the string pool (0 when absent).
    pub file_off: u32,
    /// Byte length of the file path in the string pool.
    pub file_len: u32,
}

/// Cross-snapshot stable node identity (BLAKE3 of normalized path + name + type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StableNodeKey(u64);

impl StableNodeKey {
    /// Raw digest bytes (first 8 bytes of BLAKE3).
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// Metadata for a node row used during snapshot diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeRowRef {
    /// Row index in the columnar node table.
    pub idx: usize,
    /// Snapshot-local node UUID.
    pub id: Uuid,
    /// BLAKE3 digest of extension properties (0 when absent).
    pub extension_digest: u64,
    /// Resolved node type.
    pub node_type: NodeType,
    /// Inclusive start line in the source file (0 when unknown).
    pub start_line: u32,
    /// Inclusive end line in the source file (0 when unknown).
    pub end_line: u32,
}

/// BLAKE3 digest of extension blob (0 when absent).
///
/// Absolute span fields (`end_byte`, `name_span_overflow`) are excluded so inserting
/// lines/bytes above an unchanged symbol leaves the digest stable for `rgctl diff`.
pub fn extension_digest(bytes: Option<&[u8]>) -> u64 {
    crate::columnar_snapshot::extension_digest_excluding_spans(bytes)
}

/// Derive a deterministic node [`Uuid`] from a [`StableNodeKey`].
pub fn stable_key_to_uuid(key: StableNodeKey) -> Uuid {
    Uuid::new_v5(&NAMESPACE_RGCTL, &key.as_u64().to_le_bytes())
}

/// Deterministic node id when file path is known; otherwise a fresh random v4.
pub fn deterministic_node_id(
    file_path: Option<&str>,
    name: &str,
    node_type: NodeType,
    qualified_name: Option<&str>,
) -> Uuid {
    deterministic_node_id_with_discriminator(file_path, name, node_type, qualified_name, None)
}

/// Derive a node ID with a language-supplied canonical callable discriminator.
///
/// An absent or empty discriminator preserves the existing ID contract. The
/// discriminator must describe the declaration, never its body or coordinates.
pub fn deterministic_node_id_with_discriminator(
    file_path: Option<&str>,
    name: &str,
    node_type: NodeType,
    qualified_name: Option<&str>,
    discriminator: Option<&str>,
) -> Uuid {
    match file_path {
        Some(path) => stable_key_to_uuid(stable_key_from_facets_with_discriminator(
            Some(path),
            name,
            node_type,
            qualified_name,
            discriminator,
        )),
        None => Uuid::new_v4(),
    }
}

/// Hash normalized file path, name, node type, and optional qualified name into a [`StableNodeKey`].
///
/// When `qualified_name` is present it is hashed (same-file same-simple-name symbols diverge).
/// When absent, an empty facet is hashed — **not** `start_line` — so a one-line insert above a
/// symbol cannot churn cross-commit identity for languages that omit QN.
pub fn stable_key_from_facets(
    file_path: Option<&str>,
    name: &str,
    node_type: NodeType,
    qualified_name: Option<&str>,
) -> StableNodeKey {
    stable_key_from_facets_with_discriminator(file_path, name, node_type, qualified_name, None)
}

/// Hash stable declaration facets and an optional canonical callable discriminator.
///
/// The optional facet is domain-separated and length-prefixed. Empty values are
/// treated as absent so callers without callable metadata retain existing keys.
pub fn stable_key_from_facets_with_discriminator(
    file_path: Option<&str>,
    name: &str,
    node_type: NodeType,
    qualified_name: Option<&str>,
    discriminator: Option<&str>,
) -> StableNodeKey {
    let mut hasher = blake3::Hasher::new();
    if let Some(path) = file_path {
        hasher.update(normalize_path_str(path).as_bytes());
    }
    hasher.update(&[0xff]);
    hasher.update(name.as_bytes());
    hasher.update(&[0xff]);
    hasher.update(&(node_type as u16).to_le_bytes());
    hasher.update(&[0xff]);
    if let Some(qn) = qualified_name.filter(|s| !s.is_empty()) {
        hasher.update(qn.as_bytes());
    } else {
        hasher.update(b"");
    }
    if let Some(discriminator) = discriminator.filter(|s| !s.is_empty()) {
        hasher.update(&[0xfe]);
        hasher.update(&(discriminator.len() as u64).to_le_bytes());
        hasher.update(discriminator.as_bytes());
    }
    let hash = hasher.finalize();
    StableNodeKey(u64::from_le_bytes(
        hash.as_bytes()[..8].try_into().expect("8 bytes"),
    ))
}

/// Stable key facets from a materialized [`Node`] (same contract as [`stable_key_from_row`]).
pub fn stable_key_from_node(node: &crate::schema::Node) -> StableNodeKey {
    stable_key_from_facets_with_discriminator(
        node.file_path.as_deref(),
        node.name.as_ref(),
        node.node_type,
        node.qualified_name.as_deref(),
        node.identity_discriminator(),
    )
}

/// Read stable key facets from a columnar node row without allocating strings.
pub fn stable_key_from_row(col: &ColumnarGraphMmap, idx: usize) -> Result<StableNodeKey> {
    stable_key_from_row_with_roots(col, idx, &[])
}

/// Strip a single normalized directory prefix (`root_prefix` without trailing `/`) from a
/// normalized forward-slash path, returning the relative remainder when matched on a `/` boundary.
pub fn strip_root_prefix<'a>(norm_path: &'a str, root_prefix: &str) -> Option<&'a str> {
    let root = root_prefix.trim_end_matches('/');
    if root.is_empty() {
        return None;
    }
    let rest = norm_path.strip_prefix(root)?;
    let rel = rest.strip_prefix('/')?;
    (!rel.is_empty()).then_some(rel)
}

/// Strip the first matching checkout/worktree root prefix from a normalized path.
pub fn strip_any_root_prefix<'a>(norm_path: &'a str, root_prefixes: &[&str]) -> &'a str {
    for root in root_prefixes {
        if let Some(rel) = strip_root_prefix(norm_path, root) {
            return rel;
        }
    }
    norm_path
}

/// Read stable key facets from a columnar node row, stripping any matching checkout/worktree
/// root prefix before hashing so snapshots built in different worktrees produce matching keys.
pub fn stable_key_from_row_with_roots(
    col: &ColumnarGraphMmap,
    idx: usize,
    root_prefixes: &[&str],
) -> Result<StableNodeKey> {
    let row = col.node_row_at(idx)?;
    let (str_base, str_len) = col.string_pool_bounds();
    let mmap = col.mmap_bytes();
    let name = string_at(mmap, str_base, str_len, row.name_off, row.name_len)?;
    let file_path = optional_string_at(
        mmap,
        str_base,
        str_len,
        row.file_path_off,
        row.file_path_len,
    )?;
    let node_type = crate::columnar_snapshot::node_type_from_u16(
        row.node_type & crate::columnar_snapshot::NODE_TYPE_MASK,
    )?;
    let qn = col.node_qualified_name_str(idx)?;
    let disc = col.node_identity_discriminator_str(idx)?;
    if root_prefixes.is_empty() {
        return Ok(stable_key_from_facets_with_discriminator(
            file_path, name, node_type, qn, disc,
        ));
    }

    let norm_fp = file_path.map(normalize_path_str);
    let stripped_fp = norm_fp
        .as_deref()
        .map(|p| strip_any_root_prefix(p, root_prefixes));
    let norm_name = (node_type == NodeType::File).then(|| normalize_path_str(name));
    let stripped_name = norm_name
        .as_deref()
        .map(|n| strip_any_root_prefix(n, root_prefixes))
        .unwrap_or(name);

    Ok(stable_key_from_facets_with_discriminator(
        stripped_fp,
        stripped_name,
        node_type,
        qn,
        disc,
    ))
}

fn is_abs_normalized_path(s: &str) -> bool {
    s.starts_with('/')
        || (s.len() >= 3
            && s.as_bytes()[0].is_ascii_alphabetic()
            && s.as_bytes()[1] == b':'
            && s.as_bytes()[2] == b'/')
}

fn collect_snapshot_file_paths(col: &ColumnarGraphMmap) -> Result<Vec<String>> {
    let (str_base, str_len) = col.string_pool_bounds();
    let mmap = col.mmap_bytes();
    let file_type_code = crate::columnar_snapshot::node_type_to_u16(NodeType::File);
    let mut paths = Vec::new();
    for idx in 0..col.node_count() {
        let row = col.node_row_at(idx)?;
        if (row.node_type & crate::columnar_snapshot::NODE_TYPE_MASK) != file_type_code {
            continue;
        }
        let raw = optional_string_at(
            mmap,
            str_base,
            str_len,
            row.file_path_off,
            row.file_path_len,
        )?
        .or_else(|| string_at(mmap, str_base, str_len, row.name_off, row.name_len).ok());
        if let Some(p) = raw
            && !p.is_empty()
            && p != "<external>"
        {
            paths.push(normalize_path_str(p).into_owned());
        }
    }
    if paths.is_empty() {
        // Synthetic test snapshots may omit `NodeType::File` nodes; sample distinct `file_path`s.
        let mut seen = HashSet::new();
        for idx in 0..col.node_count() {
            let row = col.node_row_at(idx)?;
            let Some(p) = optional_string_at(
                mmap,
                str_base,
                str_len,
                row.file_path_off,
                row.file_path_len,
            )?
            else {
                continue;
            };
            if p.is_empty() || p == "<external>" {
                continue;
            }
            let norm = normalize_path_str(p).into_owned();
            if seen.insert(norm.clone()) {
                paths.push(norm);
                if paths.len() >= 4096 {
                    break;
                }
            }
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

fn longest_common_dir_prefix<'a>(paths: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut prefix: Option<&'a str> = None;
    for p in paths {
        let (dir, _) = p.rsplit_once('/')?;
        prefix = Some(match prefix {
            None => dir,
            Some(cur) => common_dir_prefix(cur, dir),
        });
        if prefix == Some("") {
            return None;
        }
    }
    prefix.filter(|s| !s.is_empty()).map(str::to_owned)
}

fn common_dir_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let mut last_sep = 0usize;
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let limit = ab.len().min(bb.len());
    for i in 0..limit {
        if ab[i] != bb[i] {
            return &a[..last_sep];
        }
        if ab[i] == b'/' {
            last_sep = i;
        }
    }
    if ab.len() == bb.len() {
        return a;
    }
    if ab.len() > bb.len() && ab[limit] == b'/' {
        return &a[..limit];
    }
    if bb.len() > ab.len() && bb[limit] == b'/' {
        return a;
    }
    &a[..last_sep]
}

fn aligned_root_pair<'a>(base_path: &'a str, head_path: &'a str) -> (String, String) {
    let b_segs: Vec<&str> = base_path.split('/').collect();
    let h_segs: Vec<&str> = head_path.split('/').collect();
    let mut shared = 0usize;
    while shared < b_segs.len()
        && shared < h_segs.len()
        && b_segs[b_segs.len() - 1 - shared] == h_segs[h_segs.len() - 1 - shared]
    {
        shared += 1;
    }
    let b_root = b_segs[..b_segs.len() - shared].join("/");
    let h_root = h_segs[..h_segs.len() - shared].join("/");
    (b_root, h_root)
}

fn path_covered_by(path: &str, roots: &[&str]) -> bool {
    if !is_abs_normalized_path(path) {
        return true;
    }
    roots
        .iter()
        .any(|root| !root.is_empty() && strip_root_prefix(path, root).is_some())
}

/// Infer a snapshot's checkout/worktree root prefix by matching stored absolute file paths
/// against known repo-relative paths (e.g. from `git diff`).
pub fn infer_snapshot_root_from_hints(
    col: &ColumnarGraphMmap,
    rel_paths: &[&str],
) -> Result<Option<String>> {
    if rel_paths.is_empty() {
        return Ok(None);
    }
    let norm_rels: Vec<String> = rel_paths
        .iter()
        .map(|r| {
            normalize_path_str(r)
                .trim_start_matches("./")
                .trim_start_matches('/')
                .to_owned()
        })
        .filter(|r| !r.is_empty())
        .collect();
    if norm_rels.is_empty() {
        return Ok(None);
    }
    let files = collect_snapshot_file_paths(col)?;
    for p in &files {
        if !is_abs_normalized_path(p) {
            continue;
        }
        for rel in &norm_rels {
            if p.len() > rel.len() + 1
                && p.ends_with(rel.as_str())
                && p.as_bytes()[p.len() - rel.len() - 1] == b'/'
            {
                let prefix = &p[..p.len() - rel.len() - 1];
                if !prefix.is_empty() {
                    return Ok(Some(prefix.to_owned()));
                }
            }
        }
    }
    Ok(None)
}

/// Infer a snapshot's checkout/worktree root prefix by matching stored absolute file paths
/// against files that exist on disk under `repo_root`.
pub fn infer_snapshot_root_against_dir(
    col: &ColumnarGraphMmap,
    repo_root: &Path,
) -> Result<Option<String>> {
    let files = collect_snapshot_file_paths(col)?;
    let mut checked = 0usize;
    for p in &files {
        if !is_abs_normalized_path(p) {
            continue;
        }
        checked += 1;
        for (pos, byte) in p.bytes().enumerate() {
            if byte != b'/' || pos == 0 || pos + 1 >= p.len() {
                continue;
            }
            let rel = &p[pos + 1..];
            if repo_root.join(rel).exists() {
                return Ok(Some(p[..pos].to_owned()));
            }
        }
        if checked >= 16 {
            break;
        }
    }
    Ok(None)
}

/// Detect mismatched checkout/worktree root prefixes between a `(base, head)` snapshot pair.
///
/// Returns `(base_roots, head_roots)` to strip when computing cross-snapshot `StableNodeKey`s.
/// Both vectors are empty on the fast path when `base` and `head` already share the same root
/// or both use repo-relative paths.
pub fn infer_pair_root_prefixes(
    base: &ColumnarGraphMmap,
    head: &ColumnarGraphMmap,
) -> Result<(Vec<String>, Vec<String>)> {
    let base_files = collect_snapshot_file_paths(base)?;
    let head_files = collect_snapshot_file_paths(head)?;

    let base_abs_count = base_files
        .iter()
        .filter(|p| is_abs_normalized_path(p))
        .count();
    let head_abs_count = head_files
        .iter()
        .filter(|p| is_abs_normalized_path(p))
        .count();
    if base_abs_count == 0 && head_abs_count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }

    let base_lcp = longest_common_dir_prefix(
        base_files
            .iter()
            .map(String::as_str)
            .filter(|p| is_abs_normalized_path(p)),
    );
    let head_lcp = longest_common_dir_prefix(
        head_files
            .iter()
            .map(String::as_str)
            .filter(|p| is_abs_normalized_path(p)),
    );
    if base_abs_count == base_files.len()
        && head_abs_count == head_files.len()
        && base_lcp.is_some()
        && base_lcp == head_lcp
    {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut base_by_name: HashMap<&str, Vec<&str>> = HashMap::new();
    for p in &base_files {
        let basename = p.rsplit_once('/').map_or(p.as_str(), |(_, b)| b);
        let bucket = base_by_name.entry(basename).or_default();
        if bucket.len() < 16 {
            bucket.push(p.as_str());
        }
    }

    let mut votes: BTreeMap<(String, String), usize> = BTreeMap::new();
    for hp in &head_files {
        let basename = hp.rsplit_once('/').map_or(hp.as_str(), |(_, b)| b);
        let Some(cands) = base_by_name.get(basename) else {
            continue;
        };
        for &bp in cands {
            if bp == hp.as_str() {
                continue;
            }
            let pair = aligned_root_pair(bp, hp.as_str());
            if pair.0 != pair.1 {
                *votes.entry(pair).or_default() += 1;
            }
        }
    }

    let mut ranked: Vec<((String, String), usize)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for ((b_root, h_root), _count) in ranked {
        let base_ok = if b_root.is_empty() {
            base_abs_count == 0
        } else {
            base_files
                .iter()
                .all(|p| path_covered_by(p, &[b_root.as_str()]))
        };
        if !base_ok {
            continue;
        }
        let head_ok = if h_root.is_empty() && b_root.is_empty() {
            head_abs_count == 0
        } else {
            head_files
                .iter()
                .all(|p| path_covered_by(p, &[h_root.as_str(), b_root.as_str()]))
        };
        if !head_ok {
            continue;
        }

        let mut base_roots = Vec::new();
        if !b_root.is_empty() {
            base_roots.push(b_root.clone());
        }
        let mut head_roots = Vec::new();
        if !h_root.is_empty() {
            head_roots.push(h_root.clone());
        }
        if !b_root.is_empty()
            && head_files
                .iter()
                .any(|p| strip_root_prefix(p, &b_root).is_some())
        {
            head_roots.push(b_root);
        }
        head_roots.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        head_roots.dedup();
        return Ok((base_roots, head_roots));
    }

    Ok((Vec::new(), Vec::new()))
}

/// Repo-relative path used for PR scope filtering (file path or file-node name).
pub fn node_scope_path_at(col: &ColumnarGraphMmap, idx: usize) -> Result<Option<&str>> {
    let row = col.node_row_at(idx)?;
    let (str_base, str_len) = col.string_pool_bounds();
    let mmap = col.mmap_bytes();
    let name = string_at(mmap, str_base, str_len, row.name_off, row.name_len)?;
    let file_path = optional_string_at(
        mmap,
        str_base,
        str_len,
        row.file_path_off,
        row.file_path_len,
    )?;
    let node_type = crate::columnar_snapshot::node_type_from_u16(
        row.node_type & crate::columnar_snapshot::NODE_TYPE_MASK,
    )?;
    Ok(file_path.or_else(|| {
        if node_type == NodeType::File {
            Some(name)
        } else {
            None
        }
    }))
}

/// Build [`NodeRowRef`] for diff classification.
pub fn node_row_ref(col: &ColumnarGraphMmap, idx: usize) -> Result<NodeRowRef> {
    let row = col.node_row_at(idx)?;
    let node_type = crate::columnar_snapshot::node_type_from_u16(
        row.node_type & crate::columnar_snapshot::NODE_TYPE_MASK,
    )?;
    let ext_digest = extension_digest(col.extension_bytes_at(idx)?);
    Ok(NodeRowRef {
        idx,
        id: Uuid::from_bytes(row.id),
        extension_digest: ext_digest,
        node_type,
        start_line: row.start_line,
        end_line: row.end_line,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Node, NodeType};
    use crate::write_columnar_from_nodes_edges;
    use memmap2::Mmap;
    use std::fs::File;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn open_columnar(nodes: Vec<Node>) -> (TempDir, ColumnarGraphMmap) {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("snap.bin");
        write_columnar_from_nodes_edges(nodes, vec![], &path).unwrap();
        let file = File::open(&path).unwrap();
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        (tmp, ColumnarGraphMmap::open(mmap).unwrap())
    }

    #[test]
    fn overload_discriminators_produce_distinct_keys_and_ids() {
        let key = |signature| {
            stable_key_from_facets_with_discriminator(
                Some("Library.java"),
                "quote",
                NodeType::Function,
                Some("demo.Library.quote"),
                Some(signature),
            )
        };
        let int_key = key("(int)");
        let string_key = key("(java.lang.String)");
        assert_ne!(int_key, string_key);
        assert_ne!(stable_key_to_uuid(int_key), stable_key_to_uuid(string_key));
        assert_eq!(
            stable_key_to_uuid(int_key),
            deterministic_node_id_with_discriminator(
                Some("Library.java"),
                "quote",
                NodeType::Function,
                Some("demo.Library.quote"),
                Some("(int)"),
            ),
        );
    }

    #[test]
    fn optional_discriminator_preserves_existing_identity_contract() {
        let legacy_key = stable_key_from_facets(
            Some("Library.java"),
            "quote",
            NodeType::Function,
            Some("demo.Library.quote"),
        );
        let legacy_id = deterministic_node_id(
            Some("Library.java"),
            "quote",
            NodeType::Function,
            Some("demo.Library.quote"),
        );
        for discriminator in [None, Some("")] {
            assert_eq!(
                legacy_key,
                stable_key_from_facets_with_discriminator(
                    Some("Library.java"),
                    "quote",
                    NodeType::Function,
                    Some("demo.Library.quote"),
                    discriminator,
                )
            );
            assert_eq!(
                legacy_id,
                deterministic_node_id_with_discriminator(
                    Some("Library.java"),
                    "quote",
                    NodeType::Function,
                    Some("demo.Library.quote"),
                    discriminator,
                )
            );
        }
    }

    #[test]
    fn discriminator_does_not_replace_owner_or_node_kind() {
        let key = |owner, kind| {
            stable_key_from_facets_with_discriminator(
                Some("Library.java"),
                "quote",
                kind,
                Some(owner),
                Some("(int)"),
            )
        };
        assert_ne!(
            key("demo.A.quote", NodeType::Function),
            key("demo.B.quote", NodeType::Function)
        );
        assert_ne!(
            key("demo.A.quote", NodeType::Function),
            key("demo.A.quote", NodeType::Variable)
        );
    }

    #[test]
    fn stable_key_equal_across_different_uuids() {
        let a = Node::new(NodeType::Function, "foo").with_file_path("src/a.rs");
        let b = Node::new(NodeType::Function, "foo").with_file_path("src/a.rs");
        assert_eq!(a.id, b.id);
        let expected_id = a.id;

        let (_tmp_a, col_a) = open_columnar(vec![a]);
        let (_tmp_b, col_b) = open_columnar(vec![b]);

        let key_a = stable_key_from_row(&col_a, 0).unwrap();
        let key_b = stable_key_from_row(&col_b, 0).unwrap();
        assert_eq!(key_a, key_b);
        assert_eq!(expected_id, stable_key_to_uuid(key_a));
    }

    #[test]
    fn deterministic_node_id_without_file_path_is_random() {
        let a = Node::new(NodeType::Variable, "orphan_env");
        let b = Node::new(NodeType::Variable, "orphan_env");
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn deterministic_node_id_changes_on_rename() {
        let login = Node::new(NodeType::Function, "login").with_file_path("auth.rs");
        let auth = Node::new(NodeType::Function, "authenticate").with_file_path("auth.rs");
        assert_ne!(login.id, auth.id);
    }

    #[test]
    fn deterministic_node_id_disambiguates_by_qualified_name() {
        let a = Node::new(NodeType::Function, "$lambda$0")
            .with_file_path("AuthService.java")
            .with_qualified_name("AuthService.login.$lambda$0")
            .with_location(63, 63);
        let b = Node::new(NodeType::Function, "$lambda$0")
            .with_file_path("AuthService.java")
            .with_qualified_name("AuthService.currentUser.$lambda$0")
            .with_location(77, 77);
        assert_ne!(a.id, b.id, "per-owner lambdas must not share a UUID");
    }

    #[test]
    fn start_line_shift_without_qn_keeps_stable_key() {
        // Cross-commit identity must not churn when a line is inserted above a
        // symbol that has no qualified_name (TS/JS/Python/Go/C++ common case).
        let a = Node::new(NodeType::Function, "dup")
            .with_file_path("f.ts")
            .with_location(10, 12);
        let b = Node::new(NodeType::Function, "dup")
            .with_file_path("f.ts")
            .with_location(40, 42);
        assert_eq!(a.id, b.id);
        assert_eq!(
            stable_key_from_facets(Some("f.ts"), "dup", NodeType::Function, None),
            stable_key_from_facets(Some("f.ts"), "dup", NodeType::Function, None),
        );
    }

    #[test]
    fn stable_key_from_row_reads_qn_without_materialize() {
        let node = Node::new(NodeType::Function, "$lambda$0")
            .with_file_path("AuthService.java")
            .with_qualified_name("AuthService.login.$lambda$0");
        let expected = stable_key_from_facets(
            Some("AuthService.java"),
            "$lambda$0",
            NodeType::Function,
            Some("AuthService.login.$lambda$0"),
        );
        let (_tmp, col) = open_columnar(vec![node]);
        assert_eq!(
            col.node_qualified_name_str(0).unwrap(),
            Some("AuthService.login.$lambda$0")
        );
        assert_eq!(stable_key_from_row(&col, 0).unwrap(), expected);
    }

    #[test]
    fn stable_key_differs_for_distinct_nodes() {
        let a = Node::new(NodeType::Function, "foo").with_file_path("src/a.rs");
        let b = Node::new(NodeType::Function, "bar").with_file_path("src/a.rs");
        let (_tmp_a, col_a) = open_columnar(vec![a]);
        let (_tmp_b, col_b) = open_columnar(vec![b]);
        assert_ne!(
            stable_key_from_row(&col_a, 0).unwrap(),
            stable_key_from_row(&col_b, 0).unwrap()
        );
    }

    #[test]
    fn extension_digest_changes_when_extension_differs() {
        let plain = Node::new(NodeType::Function, "fn").with_file_path("x.rs");
        let with_props = Node::new(NodeType::Function, "fn")
            .with_file_path("x.rs")
            .with_property("k".into(), "v".into());

        let (_tmp_plain, col_plain) = open_columnar(vec![plain]);
        let (_tmp_props, col_props) = open_columnar(vec![with_props]);

        let d0 = node_row_ref(&col_plain, 0).unwrap().extension_digest;
        let d1 = node_row_ref(&col_props, 0).unwrap().extension_digest;
        assert_ne!(d0, d1);
        assert_eq!(
            stable_key_from_row(&col_plain, 0).unwrap(),
            stable_key_from_row(&col_props, 0).unwrap()
        );
    }

    #[test]
    fn extension_digest_is_stable_for_identical_properties() {
        let mk = || {
            Node::new(NodeType::Function, "fn")
                .with_file_path("x.rs")
                .with_property("cyclomatic".into(), "1".into())
                .with_property("cognitive".into(), "2".into())
                .with_property("loc".into(), "3".into())
                .with_property("nesting_depth".into(), "4".into())
        };

        let (_t0, c0) = open_columnar(vec![mk()]);
        let baseline = node_row_ref(&c0, 0).unwrap().extension_digest;

        for i in 0..50 {
            let (_t, c) = open_columnar(vec![mk()]);
            let d = node_row_ref(&c, 0).unwrap().extension_digest;
            assert_eq!(
                d, baseline,
                "digest differs on iteration {i} for identical input"
            );
        }
    }

    #[test]
    fn extension_digest_invariant_under_line_and_byte_shifts() {
        let base = Node::new(NodeType::Function, "process")
            .with_file_path("svc.rs")
            .with_qualified_name("svc::process")
            .with_location(10, 20)
            .with_byte_spans(Some(120), Some(340), Some(4), None, None)
            .with_property("cyclomatic".into(), "2".into());
        let shifted = Node::new(NodeType::Function, "process")
            .with_file_path("svc.rs")
            .with_qualified_name("svc::process")
            .with_location(60, 70)
            .with_byte_spans(Some(920), Some(1140), Some(4), None, None)
            .with_property("cyclomatic".into(), "2".into());

        assert_eq!(
            stable_key_from_node(&base),
            stable_key_from_node(&shifted),
            "StableNodeKey must ignore absolute line/byte coordinates"
        );

        let (_t0, c0) = open_columnar(vec![base]);
        let (_t1, c1) = open_columnar(vec![shifted]);
        let d0 = node_row_ref(&c0, 0).unwrap().extension_digest;
        let d1 = node_row_ref(&c1, 0).unwrap().extension_digest;
        assert_eq!(
            d0, d1,
            "extension_digest must ignore end_byte / absolute span shifts"
        );
        assert_eq!(
            stable_key_from_row(&c0, 0).unwrap(),
            stable_key_from_row(&c1, 0).unwrap()
        );
    }
}
