//! Field-write facts for hybrid CPG mutation queries (Phase 1).
//!
//! Extracts `obj.member = …` / `this.member = …` from CFG statement `defined_vars`
//! (compound names produced by [`crate::def_use`]), then best-effort types receivers
//! from function parameters + language-specific locals.

use crate::cfg::{ControlFlowGraph, DefVar};
use crate::cfg_pdg_archive::CfgPdgArchive;
use crate::field_write_locals::{build_file_local_types_index, language_from_path};
use rayon::prelude::*;
use rgctl_error::{Error, Result};
use rgctl_graph::schema::Node;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// On-disk filename under `.rgctl/analysis/`.
pub const FIELD_WRITE_INDEX_FILE: &str = "field_write.index.bin";
/// Index format version.
pub const FIELD_WRITE_INDEX_VERSION: u32 = 1;

/// Classification of a field write site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldWriteKind {
    /// `obj.field =` with a resolved receiver type.
    DirectField,
    /// `this.field =` (or language equivalent) with known enclosing type.
    ThisField,
    /// Receiver type could not be resolved.
    Unresolved,
}

/// One field assignment site in L_proc.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldWrite {
    /// Enclosing function UUID (L_repo).
    pub function_id: Uuid,
    /// Enclosing function simple name.
    pub function_name: String,
    /// True when the enclosing function is a constructor / `<init>`.
    pub is_constructor: bool,
    /// Base local (`order`, `this`), when known.
    pub receiver_local: Option<String>,
    /// Resolved type name (`OrderDTO`), when known.
    pub receiver_type: Option<String>,
    /// Field / member name (`status`).
    pub member: String,
    /// Source file path.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// Statement text snippet.
    pub code_snippet: String,
    /// Resolution kind.
    pub kind: FieldWriteKind,
}

/// Compact mutation index for `cpg mutations`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FieldWriteIndex {
    /// Format version.
    pub version: u32,
    /// Graph digest when built (optional invalidation hint).
    pub graph_digest: Option<String>,
    /// All write sites.
    pub writes: Vec<FieldWrite>,
}

/// Filters for [`FieldWriteIndex::query`].
#[derive(Debug, Clone, Default)]
pub struct MutationQuery {
    /// Required receiver type (simple or FQN suffix match).
    pub type_name: String,
    /// Drop constructor writes when true.
    pub exclude_ctors: bool,
    /// Optional member name filter.
    pub member: Option<String>,
    /// Include [`FieldWriteKind::Unresolved`] rows.
    pub include_unresolved: bool,
}

impl FieldWriteIndex {
    /// Default path under a repository root.
    pub fn default_path(repo_root: &Path) -> PathBuf {
        repo_root
            .join(".rgctl")
            .join("analysis")
            .join(FIELD_WRITE_INDEX_FILE)
    }

    /// Build from a CFG/PDG archive and L_repo function nodes.
    ///
    /// Groups by source file and processes files in parallel (caller should install
    /// [`rgctl_pipeline::with_large_pool`] when available).
    pub fn build_from_archive(
        archive: &CfgPdgArchive,
        functions: &[Node],
        graph_digest: Option<String>,
        repo_root: Option<&Path>,
        preloaded_sources: Option<&HashMap<String, Arc<String>>>,
    ) -> Self {
        let by_id: HashMap<Uuid, &Node> = functions.iter().map(|n| (n.id, n)).collect();

        let mut by_file: HashMap<String, Vec<Uuid>> = HashMap::new();
        for record in archive.records.values() {
            let func = by_id.get(&record.function_id).copied();
            let file = record
                .file_path
                .clone()
                .or_else(|| func.and_then(|n| n.file_path.as_ref().map(|s| s.to_string())))
                .unwrap_or_default();
            by_file.entry(file).or_default().push(record.function_id);
        }

        let repo_root = repo_root.map(Path::to_path_buf);
        let file_groups: Vec<(String, Vec<Uuid>)> = by_file.into_iter().collect();

        let mut writes: Vec<FieldWrite> = file_groups
            .into_par_iter()
            .flat_map(|(file, ids)| {
                process_file_records(
                    &file,
                    &ids,
                    archive,
                    &by_id,
                    repo_root.as_deref(),
                    preloaded_sources,
                )
            })
            .collect();

        writes.sort_by(|a, b| {
            (&a.file, a.line, &a.function_id, &a.member, &a.code_snippet).cmp(&(
                &b.file,
                b.line,
                &b.function_id,
                &b.member,
                &b.code_snippet,
            ))
        });

        Self {
            version: FIELD_WRITE_INDEX_VERSION,
            graph_digest,
            writes,
        }
    }

    /// Persist with a small magic header.
    pub fn write_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload = bincode::serialize(self)
            .map_err(|e| Error::SerdeError(format!("field_write index: {e}")))?;
        let mut bytes = Vec::with_capacity(8 + payload.len());
        bytes.extend_from_slice(b"RBFW");
        bytes.extend_from_slice(&FIELD_WRITE_INDEX_VERSION.to_le_bytes());
        bytes.extend_from_slice(&payload);
        fs::write(path, bytes)?;
        Ok(())
    }

    /// Load from disk.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 8 || &bytes[0..4] != b"RBFW" {
            return Err(Error::SerdeError("invalid field_write index magic".into()));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
        if version != FIELD_WRITE_INDEX_VERSION {
            return Err(Error::SerdeError(format!(
                "unsupported field_write index version {version}"
            )));
        }
        bincode::deserialize(&bytes[8..])
            .map_err(|e| Error::SerdeError(format!("field_write index: {e}")))
    }

    /// Open if present.
    pub fn open_if_exists(repo_root: &Path) -> Result<Option<Self>> {
        let path = Self::default_path(repo_root);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(Self::load_from_path(&path)?))
    }

    /// Filter write sites for the OrderDTO-style mutation query.
    pub fn query(&self, q: &MutationQuery) -> Vec<&FieldWrite> {
        let want = normalize_type_name(&q.type_name);
        self.writes
            .iter()
            .filter(|w| {
                if q.exclude_ctors && w.is_constructor {
                    return false;
                }
                if let Some(m) = &q.member
                    && w.member != *m
                {
                    return false;
                }
                match w.kind {
                    FieldWriteKind::Unresolved => {
                        if !q.include_unresolved {
                            return false;
                        }
                        // Unresolved rows never match a concrete type filter unless
                        // the caller only wants the unresolved bucket (empty type).
                        want.is_empty()
                    }
                    FieldWriteKind::DirectField | FieldWriteKind::ThisField => w
                        .receiver_type
                        .as_ref()
                        .map(|t| type_matches(t, &want))
                        .unwrap_or(false),
                }
            })
            .collect()
    }
}

fn type_matches(have: &str, want: &str) -> bool {
    if want.is_empty() {
        return true;
    }
    let have_n = normalize_type_name(have);
    have_n == want
        || have_n
            .strip_suffix(want)
            .is_some_and(|prefix| prefix.ends_with('.') || prefix.ends_with("::"))
}

fn normalize_type_name(name: &str) -> String {
    let bare = name.split('<').next().unwrap_or(name).trim();
    let bare = bare
        .trim_start_matches("const ")
        .trim()
        .trim_start_matches('*')
        .trim()
        .trim_start_matches("&mut ")
        .trim_start_matches('&')
        .trim();
    bare.rsplit('.')
        .next()
        .unwrap_or(bare)
        .rsplit("::")
        .next()
        .unwrap_or(bare)
        .rsplit('\\')
        .next()
        .unwrap_or(bare)
        .trim()
        .to_string()
}

fn is_constructor_node(node: &Node) -> bool {
    node.properties
        .get("is_constructor")
        .map(|v| v == "true")
        .unwrap_or(false)
        || node
            .qualified_name
            .as_deref()
            .is_some_and(|q| q.ends_with(".<init>") || q.contains("::<init>"))
}

fn function_name_looks_like_ctor(name: &str, func: Option<&Node>) -> bool {
    if let Some(node) = func
        && let Some(enclosing) = enclosing_type_name(node)
    {
        return name == enclosing;
    }
    false
}

fn enclosing_type_name(node: &Node) -> Option<String> {
    if let Some(qn) = &node.qualified_name {
        if (qn.ends_with(".<init>") || qn.contains("::<init>"))
            && let Some(owner) = qn.strip_suffix(".<init>")
        {
            return Some(owner.to_string());
        }
        if let Some((owner, _)) = qn.rsplit_once('#') {
            return Some(owner.to_string());
        }
        if let Some((owner, _)) = qn.rsplit_once('.') {
            return Some(owner.to_string());
        }
        if let Some((owner, _)) = qn.rsplit_once("::") {
            return Some(owner.to_string());
        }
    }
    node.properties.get("member_of").cloned()
}

fn process_file_records(
    file: &str,
    ids: &[Uuid],
    archive: &CfgPdgArchive,
    by_id: &HashMap<Uuid, &Node>,
    repo_root: Option<&Path>,
    preloaded_sources: Option<&HashMap<String, Arc<String>>>,
) -> Vec<FieldWrite> {
    let mut function_names = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(record) = archive.records.get(id) else {
            continue;
        };
        let func = by_id.get(id).copied();
        let function_name = if record.function_name.is_empty() {
            func.map(|n| n.name.to_string())
                .unwrap_or_else(|| "unknown".to_string())
        } else {
            record.function_name.clone()
        };
        function_names.push(function_name);
    }

    let source = preloaded_sources
        .and_then(|m| m.get(file).cloned())
        .or_else(|| load_source(file, repo_root).map(Arc::new));
    let file_types = source.as_ref().map(|src| {
        build_file_local_types_index(&language_from_path(file), src.as_str(), &function_names)
    });

    let mut file_writes = Vec::new();
    let mut type_env = HashMap::new();
    for (id, function_name) in ids.iter().zip(function_names.iter()) {
        let Some(record) = archive.records.get(id) else {
            continue;
        };
        let func = by_id.get(id).copied();
        let is_constructor = func.map(is_constructor_node).unwrap_or(false)
            || function_name_looks_like_ctor(function_name, func);
        type_env.clear();
        merge_type_env(func, &record.cfg, function_name, &mut type_env);
        if let Some(locals) = file_types.as_ref().and_then(|m| m.get(function_name)) {
            for (k, v) in locals {
                type_env.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        extract_writes_from_cfg(
            &record.cfg,
            *id,
            function_name,
            is_constructor,
            file,
            &type_env,
            &mut file_writes,
        );
    }
    file_writes
}

fn merge_type_env(
    func: Option<&Node>,
    cfg: &ControlFlowGraph,
    _function_name: &str,
    type_env: &mut HashMap<String, String>,
) {
    *type_env = type_env_for_field_writes(func, cfg);
}

/// Build the receiver type environment used by field-write extraction.
///
/// Includes parameter types from the function node, `this`/`self` from the
/// enclosing type (qualified name / `member_of`), and CFG `local_types`.
/// Callers on the fused discover path must use this — passing only
/// `cfg.local_types` leaves `ThisField` writes unresolved.
pub fn type_env_for_field_writes(
    func: Option<&Node>,
    cfg: &ControlFlowGraph,
) -> HashMap<String, String> {
    let mut type_env = type_env_from_node(func);
    if let Some(node) = func
        && let Some(enclosing) = enclosing_type_name(node)
    {
        type_env.insert("this".into(), enclosing.clone());
        type_env.insert("self".into(), enclosing);
    }
    for (k, v) in &cfg.local_types {
        type_env.entry(k.clone()).or_insert_with(|| v.clone());
    }
    type_env
}

fn type_env_from_node(func: Option<&Node>) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let Some(node) = func else {
        return env;
    };
    for p in &node.parameters {
        if let Some(ty) = &p.param_type {
            env.insert(p.name.clone(), normalize_type_name(ty));
        }
    }
    env
}

fn load_source(file: &str, repo_root: Option<&Path>) -> Option<String> {
    if file.is_empty() {
        return None;
    }
    let path = Path::new(file);
    if path.is_file() {
        return fs::read_to_string(path).ok();
    }
    if let Some(root) = repo_root {
        let joined = root.join(file);
        if joined.is_file() {
            return fs::read_to_string(joined).ok();
        }
    }
    None
}

/// Extract field-write rows from a hot in-memory CFG (fused discover path).
pub fn extract_writes_from_cfg(
    cfg: &ControlFlowGraph,
    function_id: Uuid,
    function_name: &str,
    is_constructor: bool,
    file: &str,
    type_env: &HashMap<String, String>,
    out: &mut Vec<FieldWrite>,
) {
    for block in cfg.blocks.values() {
        for stmt in &block.statements {
            for def in &stmt.defined_vars {
                let DefVar::Field { receiver, member } = def else {
                    continue;
                };
                if member.is_empty() {
                    continue;
                }
                let receiver_key = receiver.trim_start_matches('$');
                let receiver_type = type_env
                    .get(receiver.as_str())
                    .or_else(|| type_env.get(receiver_key))
                    .cloned();
                let kind = if receiver == "this" || receiver == "self" {
                    if receiver_type.is_some() {
                        FieldWriteKind::ThisField
                    } else {
                        FieldWriteKind::Unresolved
                    }
                } else if receiver_type.is_some() {
                    FieldWriteKind::DirectField
                } else {
                    FieldWriteKind::Unresolved
                };
                out.push(FieldWrite {
                    function_id,
                    function_name: function_name.to_string(),
                    is_constructor,
                    receiver_local: Some(receiver.clone()),
                    receiver_type,
                    member: member.clone(),
                    file: file.to_string(),
                    line: stmt.line,
                    code_snippet: stmt.text.clone(),
                    kind,
                });
            }
        }
    }
}

/// Build index from archive on disk (or in-memory) and write beside the archive.
pub fn build_and_save_field_write_index(
    repo_root: &Path,
    archive: &CfgPdgArchive,
    functions: &[Node],
    graph_digest: Option<String>,
    preloaded_sources: Option<&HashMap<String, Arc<String>>>,
) -> Result<(PathBuf, usize)> {
    let index = FieldWriteIndex::build_from_archive(
        archive,
        functions,
        graph_digest,
        Some(repo_root),
        preloaded_sources,
    );
    let count = index.writes.len();
    let path = FieldWriteIndex::default_path(repo_root);
    index.write_to_path(&path)?;
    Ok((path, count))
}

#[cfg(test)]
#[path = "tests/field_write_tests.rs"]
mod tests;
