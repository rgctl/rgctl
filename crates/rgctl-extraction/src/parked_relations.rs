//! Parked unresolved / external-stub relations for cross-repo `rgctl merge`.

use rgctl_error::{Error, Result};
use rgctl_plugin_api::{DeferredBinding, RelationType};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use uuid::Uuid;

/// Magic bytes for `.rgctl/parked_relations.bin`.
pub const PARKED_RELATIONS_MAGIC: &[u8; 4] = b"RBPK";
/// Schema version for parked relation archives with typed binding evidence.
pub const PARKED_RELATIONS_VERSION: u32 = 4;
/// Relative artifact name under `.rgctl/`.
pub const PARKED_RELATIONS_FILE: &str = "parked_relations.bin";

const OPT_STR_NONE: u32 = u32::MAX;

/// Unresolved or external-stubbed relation captured during single-repo discover.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParkedRelationRecord {
    /// Language-supplied evidence for source-free resolution.
    #[serde(default)]
    pub binding: DeferredBinding,
    /// UUID of the caller/source node in this repository.
    pub from_node_id: Uuid,
    /// Qualified name of the caller/source node.
    pub from_qualified_name: String,
    /// Repo-relative file path of the caller/source node.
    pub from_file: String,
    /// Raw target symbol name from `Relation.to`.
    pub to_name: String,
    /// Optional qualified hint from `Relation.to_qualified_hint`.
    pub to_qualified_hint: Option<String>,
    /// Optional receiver/parameter type hint.
    pub to_type_hint: Option<String>,
    /// Module/package path imported in `from_file` that binds the target.
    pub import_module_hint: Option<String>,
    /// Original relation kind (`Calls`, `Uses`, `Extends`, `Implements`, `Injects`).
    pub relation_type: RelationType,
    /// 1-based call-site line.
    pub call_site_line: u32,
    /// External stub UUID when GraphBuilder emitted `<external>` for this target.
    pub stub_node_id: Option<Uuid>,
}

#[derive(Serialize)]
struct InternedParkedArchiveRef<'a> {
    strings: Vec<&'a str>,
    records: Vec<CompactParkedRecord>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
struct InternedParkedArchiveOwned<T> {
    strings: Vec<String>,
    records: Vec<T>,
}

#[derive(Serialize, Deserialize)]
struct CompactParkedRecord {
    record: CompactParkedRecordV2,
    binding: DeferredBinding,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
struct CompactParkedRecordV3 {
    record: CompactParkedRecordV2,
    requires_source_binding: bool,
}

#[derive(Serialize, Deserialize)]
struct CompactParkedRecordV2 {
    from_node_id: Uuid,
    from_qualified_name: u32,
    from_file: u32,
    to_name: u32,
    to_qualified_hint: u32,
    to_type_hint: u32,
    import_module_hint: u32,
    relation_type: RelationType,
    call_site_line: u32,
    stub_node_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct LegacyParkedRelationRecord {
    from_node_id: Uuid,
    from_qualified_name: String,
    from_file: String,
    to_name: String,
    to_qualified_hint: Option<String>,
    to_type_hint: Option<String>,
    import_module_hint: Option<String>,
    relation_type: RelationType,
    call_site_line: u32,
    stub_node_id: Option<Uuid>,
}

// Older archives encoded Go package bindings in hints. Interpret that
// encoding once on read; new records carry the selected policy's decision.
fn legacy_binding(record: &ParkedRelationRecord) -> DeferredBinding {
    if !record.from_file.ends_with(".go") {
        return DeferredBinding::Hints;
    }
    let Some(module) = record.import_module_hint.as_deref() else {
        return DeferredBinding::Hints;
    };
    match record.relation_type {
        RelationType::Calls
            if record
                .to_qualified_hint
                .as_deref()
                .and_then(|hint| hint.rsplit_once('.'))
                == Some((module, record.to_name.as_str())) =>
        {
            if record.to_type_hint.as_deref() == Some(module) {
                DeferredBinding::DefaultPackageCallable
            } else {
                DeferredBinding::PackageCallable
            }
        }
        RelationType::Extends | RelationType::Implements => DeferredBinding::PackageType,
        _ => DeferredBinding::Hints,
    }
}

impl From<LegacyParkedRelationRecord> for ParkedRelationRecord {
    fn from(old: LegacyParkedRelationRecord) -> Self {
        let mut record = Self {
            binding: DeferredBinding::Hints,
            from_node_id: old.from_node_id,
            from_qualified_name: old.from_qualified_name,
            from_file: old.from_file,
            to_name: old.to_name,
            to_qualified_hint: old.to_qualified_hint,
            to_type_hint: old.to_type_hint,
            import_module_hint: old.import_module_hint,
            relation_type: old.relation_type,
            call_site_line: old.call_site_line,
            stub_node_id: old.stub_node_id,
        };
        record.binding = legacy_binding(&record);
        record
    }
}

/// Serialize parked relations as `RBPK` + little-endian version + string-interned bincode payload.
pub fn save_parked_relations(path: &Path, records: &[ParkedRelationRecord]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    fn intern_str<'a>(
        s: &'a str,
        strings: &mut Vec<&'a str>,
        pool: &mut FxHashMap<&'a str, u32>,
    ) -> u32 {
        if let Some(&id) = pool.get(s) {
            id
        } else {
            let id = strings.len() as u32;
            strings.push(s);
            pool.insert(s, id);
            id
        }
    }

    let mut strings: Vec<&str> = Vec::with_capacity(records.len() / 2 + 16);
    let mut pool: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(records.len() / 2 + 16, Default::default());

    let mut compact: Vec<CompactParkedRecord> = Vec::with_capacity(records.len());
    for rec in records {
        let from_qualified_name = intern_str(&rec.from_qualified_name, &mut strings, &mut pool);
        let from_file = intern_str(&rec.from_file, &mut strings, &mut pool);
        let to_name = intern_str(&rec.to_name, &mut strings, &mut pool);
        let to_qualified_hint = rec
            .to_qualified_hint
            .as_deref()
            .map(|s| intern_str(s, &mut strings, &mut pool))
            .unwrap_or(OPT_STR_NONE);
        let to_type_hint = rec
            .to_type_hint
            .as_deref()
            .map(|s| intern_str(s, &mut strings, &mut pool))
            .unwrap_or(OPT_STR_NONE);
        let import_module_hint = rec
            .import_module_hint
            .as_deref()
            .map(|s| intern_str(s, &mut strings, &mut pool))
            .unwrap_or(OPT_STR_NONE);
        compact.push(CompactParkedRecord {
            record: CompactParkedRecordV2 {
                from_node_id: rec.from_node_id,
                from_qualified_name,
                from_file,
                to_name,
                to_qualified_hint,
                to_type_hint,
                import_module_hint,
                relation_type: rec.relation_type,
                call_site_line: rec.call_site_line,
                stub_node_id: rec.stub_node_id,
            },
            binding: rec.binding,
        });
    }
    drop(pool);

    let archive = InternedParkedArchiveRef {
        strings,
        records: compact,
    };
    let file = File::create(path)?;
    let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
    writer.write_all(PARKED_RELATIONS_MAGIC)?;
    writer.write_all(&PARKED_RELATIONS_VERSION.to_le_bytes())?;
    bincode::serialize_into(&mut writer, &archive)
        .map_err(|e| Error::SerdeError(format!("parked_relations serialize: {e}")))?;
    writer.flush()?;
    Ok(())
}

/// Load parked relations written by [`save_parked_relations`] (supports v1 through v4).
pub fn load_parked_relations(path: &Path) -> Result<Vec<ParkedRelationRecord>> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != PARKED_RELATIONS_MAGIC {
        return Err(Error::SerdeError(format!(
            "invalid parked_relations magic: {:?}",
            String::from_utf8_lossy(&magic)
        )));
    }
    let mut ver_buf = [0u8; 4];
    file.read_exact(&mut ver_buf)?;
    let version = u32::from_le_bytes(ver_buf);
    let mut payload = Vec::new();
    file.read_to_end(&mut payload)?;
    match version {
        1 => {
            let records: Vec<LegacyParkedRelationRecord> = bincode::deserialize(&payload)
                .map_err(|e| Error::SerdeError(format!("parked_relations v1 deserialize: {e}")))?;
            Ok(records.into_iter().map(Into::into).collect())
        }
        2 => decode_compact(&payload, |record| (record, None)),
        3 => decode_compact(&payload, |old: CompactParkedRecordV3| {
            (
                old.record,
                old.requires_source_binding
                    .then_some(DeferredBinding::RequiresSource),
            )
        }),
        PARKED_RELATIONS_VERSION => decode_compact(&payload, |record: CompactParkedRecord| {
            (record.record, Some(record.binding))
        }),
        _ => Err(Error::SerdeError(format!(
            "unsupported parked_relations version {version}"
        ))),
    }
}

fn decode_compact<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    parts: impl Fn(T) -> (CompactParkedRecordV2, Option<DeferredBinding>),
) -> Result<Vec<ParkedRelationRecord>> {
    let archive: InternedParkedArchiveOwned<T> = bincode::deserialize(bytes)
        .map_err(|e| Error::SerdeError(format!("parked_relations deserialize: {e}")))?;
    let get_str =
        |idx: u32| -> Result<String> {
            archive.strings.get(idx as usize).cloned().ok_or_else(|| {
                Error::SerdeError("parked_relations string index out of bounds".into())
            })
        };
    let get_opt = |idx: u32| -> Result<Option<String>> {
        if idx == OPT_STR_NONE {
            Ok(None)
        } else {
            get_str(idx).map(Some)
        }
    };
    let mut out = Vec::with_capacity(archive.records.len());
    for item in archive.records {
        let (rec, binding) = parts(item);
        let mut record = ParkedRelationRecord {
            binding: DeferredBinding::Hints,
            from_node_id: rec.from_node_id,
            from_qualified_name: get_str(rec.from_qualified_name)?,
            from_file: get_str(rec.from_file)?,
            to_name: get_str(rec.to_name)?,
            to_qualified_hint: get_opt(rec.to_qualified_hint)?,
            to_type_hint: get_opt(rec.to_type_hint)?,
            import_module_hint: get_opt(rec.import_module_hint)?,
            relation_type: rec.relation_type,
            call_site_line: rec.call_site_line,
            stub_node_id: rec.stub_node_id,
        };
        record.binding = binding.unwrap_or_else(|| legacy_binding(&record));
        out.push(record);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "tests/parked_relations_tests.rs"]
mod tests;
