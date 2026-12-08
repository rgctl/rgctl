//! Versioned source-extraction semantics and bounded unresolved-call evidence.
use crate::GraphBuilder;
use rgctl_error::{Error, Result};
use rgctl_plugin_api::Relation;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub const SEMANTICS_VERSION: u32 = 50;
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
}

fn stamp(directory: &Path) -> Option<SemanticsStamp> {
    let bytes = std::fs::read(directory.join(SEMANTICS_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl GoContextStamp {
    fn changed(&self, root: &Path) -> bool {
        self.key
            != crate::extractor::current_go_context_key(self.source_root.as_deref().unwrap_or(root))
    }
}

pub fn semantics_current(root: &Path) -> bool {
    stamp(&rgctl_graph::paths::artifact_dir(root))
        .is_some_and(|s| s.version == SEMANTICS_VERSION && s.go.is_none_or(|g| !g.changed(root)))
}

/// Invalidate existing Go bindings after a change to the module or ordered
/// search roots. A non-Go graph starts recording context when it admits Go.
pub fn go_context_requires_rebuild(snapshot: &Path, source: &Path, admitting_go: bool) -> bool {
    snapshot.parent().and_then(stamp).is_some_and(|s| {
        s.go.map_or(admitting_go, |g| {
            g.key != crate::extractor::current_go_context_key(source)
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
pub fn mark_current_with_go(store: &Path, source: &Path, key: Option<String>) -> Result<()> {
    let go = key.map(|key| GoContextStamp {
        source_root: (source != store)
            .then(|| source.canonicalize().unwrap_or_else(|_| source.to_owned())),
        key,
    });
    std::fs::write(
        rgctl_graph::paths::artifact_path(store, SEMANTICS_FILE),
        serde_json::to_vec(&SemanticsStamp {
            version: SEMANTICS_VERSION,
            go,
        })
        .map_err(|e| Error::SerdeError(e.to_string()))?,
    )?;
    Ok(())
}
