//! Versioned source-extraction semantics and bounded unresolved-call evidence.
use crate::GraphBuilder;
use rgctl_error::{Error, Result};
use rgctl_plugin_api::Relation;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
pub const SEMANTICS_VERSION: u32 = 51;
pub const DIAGNOSTIC_LIMIT: usize = 1024;
const SEMANTICS_FILE: &str = "extraction_semantics.json";
#[derive(Serialize, Deserialize)]
struct SemanticsStamp {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go: Option<GoContextStamp>,
}

#[derive(Serialize, Deserialize)]
struct GoContextStamp {
    /// Separate discovery source when artifacts live outside the boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_root: Option<PathBuf>,
    key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    selected: BTreeMap<String, Option<PathBuf>>,
}

fn stamp(directory: &Path) -> Option<SemanticsStamp> {
    let bytes = std::fs::read(directory.join(SEMANTICS_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl GoContextStamp {
    fn changed(&self, root: &Path) -> bool {
        crate::extractor::go_context_changed(root, &self.key, &self.selected)
    }
}

/// A scoped update can re-resolve changed Go package ownership inside its
/// admitted inventory, provided the stored extractor schema is current.
pub fn semantics_version_current(root: &Path) -> bool {
    stamp(&rgctl_graph::paths::artifact_dir(root)).is_some_and(|s| s.version == SEMANTICS_VERSION)
}

pub fn semantics_current(root: &Path) -> bool {
    stamp(&rgctl_graph::paths::artifact_dir(root)).is_some_and(|s| {
        s.version == SEMANTICS_VERSION
            && s.go
                .is_none_or(|g| !g.changed(g.source_root.as_deref().unwrap_or(root)))
    })
}

/// Invalidate existing Go bindings after a change to the module or ordered
/// search roots. A non-Go graph starts recording context when it admits Go.
pub fn go_context_requires_rebuild(snapshot: &Path, source: &Path, admitting_go: bool) -> bool {
    snapshot.parent().and_then(stamp).is_some_and(|s| {
        s.go.map_or(admitting_go, |g| {
            s.version != SEMANTICS_VERSION || g.changed(source)
        })
    })
}

#[derive(Debug, Serialize)]
pub struct CallableResolutionReport {
    pub schema_version: u32,
    pub unresolved_calls: usize,
    pub samples_truncated: bool,
    pub samples: Vec<Relation>,
}
pub fn save(root: &Path, builder: &mut GraphBuilder) -> Result<()> {
    let path = rgctl_graph::paths::artifact_path(root, "callable_resolution.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&builder.take_callable_resolution_report())
            .map_err(|e| Error::SerdeError(e.to_string()))?,
    )?;
    Ok(())
}
/// Mark semantics current only after the new snapshot has been persisted.
pub fn mark_current(root: &Path) -> Result<()> {
    mark_current_with_go(root, root, None)
}

/// Record the context only for inventories that actually contain Go files.
pub fn mark_current_with_go(
    store: &Path,
    source: &Path,
    extractor: Option<&crate::Extractor>,
) -> Result<()> {
    let go = extractor.map(|go| GoContextStamp {
        source_root: (source != store)
            .then(|| source.canonicalize().unwrap_or_else(|_| source.to_owned())),
        key: go.go_context_key(),
        selected: go.observed_go_imports(),
    });
    write_stamp(
        &rgctl_graph::paths::artifact_dir(store),
        &SemanticsStamp {
            version: SEMANTICS_VERSION,
            go,
        },
    )
}

/// A newly added import must participate in future search-order validation.
/// Retaining an old lookup can only trigger an earlier full re-extraction.
pub fn record_go_delta(store: &Path, extractor: &crate::Extractor) -> Result<()> {
    let observed = extractor.observed_go_imports();
    if observed.is_empty() {
        return Ok(());
    }
    let dir = rgctl_graph::paths::artifact_dir(store);
    if let Some(mut stamp) = stamp(&dir)
        && let Some(go) = stamp.go.as_mut()
        && observed.keys().any(|name| !go.selected.contains_key(name))
    {
        go.selected.extend(observed);
        write_stamp(&dir, &stamp)?;
    }
    Ok(())
}

fn write_stamp(dir: &Path, value: &SemanticsStamp) -> Result<()> {
    std::fs::write(
        dir.join(SEMANTICS_FILE),
        serde_json::to_vec(value).map_err(|e| Error::SerdeError(e.to_string()))?,
    )?;
    Ok(())
}
