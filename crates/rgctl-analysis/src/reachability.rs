//! Runtime call-path assessments over a graph snapshot and its procedural evidence.
use std::path::Path;

use rgctl_error::{Error, Result};
use rgctl_graph::{SnapshotNodeStore, schema::EdgeType};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::cfg_pdg_archive::CfgPdgArchiveMmap;

#[path = "reachability/go.rs"]
mod go;

/// Positive evidence in the combined projection. Go-wide certification of S1–S5
/// is still open. Exclusion requires complete coverage for the selected roots.
#[derive(Debug, PartialEq, Eq)]
pub enum ReachabilityAssessment {
    /// A candidate invocation path exists.
    Candidate,
    /// The evidence rules out a path for the selected roots and boundary.
    Excluded,
    /// Missing endpoint or incomplete procedural coverage.
    Unknown,
}

/// Candidate targets for one invocation and the structural evidence used to select them.
pub struct InvocationCandidates {
    /// Indexed target bodies sorted by ID.
    pub targets: Vec<Uuid>,
    /// The site was bound to an interface declaration with indexed implementations.
    pub structural_dispatch: bool,
    /// Callable-value origins supplied the targets without the opaque-call fallback.
    pub resolved_bindings: bool,
}

/// Language-specific invocation rules and coverage for one walk. Implementations
/// borrow the indexed evidence and own only traversal-local scratch state.
trait ReachabilityLanguage {
    fn can_exclude_target(&self, target: Uuid) -> bool;

    /// Append possible language-specific successors and report whether this
    /// body's invocations are fully covered, including the indexed edges.
    fn extend_candidates(&mut self, body: Uuid, pending: &mut Vec<Uuid>) -> bool;
}

#[derive(Default)]
struct ReachabilityIndex {
    bodies: FxHashSet<Uuid>,
    steps: FxHashMap<Uuid, Vec<Uuid>>,
}

impl ReachabilityIndex {
    fn record_edge(&mut self, from: Uuid, to: Uuid, kind: EdgeType) {
        let (caller, callee) = match kind {
            EdgeType::Calls => (from, to),
            EdgeType::Overrides => (to, from),
            _ => return,
        };
        self.steps.entry(caller).or_default().push(callee);
    }

    fn assess(
        &self,
        roots: &[Uuid],
        target: Uuid,
        mut language: impl ReachabilityLanguage,
    ) -> ReachabilityAssessment {
        if !self.bodies.contains(&target) {
            return ReachabilityAssessment::Unknown;
        }

        let mut complete = !roots.is_empty() && language.can_exclude_target(target);
        let mut pending = roots.to_vec();
        let mut visited = FxHashSet::default();
        while let Some(body) = pending.pop() {
            if body == target {
                return ReachabilityAssessment::Candidate;
            }
            if !visited.insert(body) {
                continue;
            }
            if !self.bodies.contains(&body) {
                complete = false;
                continue;
            }
            pending.extend(self.steps.get(&body).into_iter().flatten());
            complete &= language.extend_candidates(body, &mut pending);
        }
        if complete {
            ReachabilityAssessment::Excluded
        } else {
            ReachabilityAssessment::Unknown
        }
    }
}

/// Query-local index of possible runtime invocations.
pub struct RuntimeReachability {
    graph: ReachabilityIndex,
    go: go::GoIndex,
}

impl RuntimeReachability {
    /// Open the current graph and its archive. A missing or stale archive
    /// leaves runtime reachability unavailable until discovery rebuilds it.
    pub fn open(repo: &Path) -> Result<Option<Self>> {
        let snapshot = SnapshotNodeStore::open_from_repo(repo)?;
        let Some(archive) = CfgPdgArchiveMmap::open_if_exists(repo)? else {
            return Ok(None);
        };
        if archive.graph_digest() != Some(snapshot.content_digest()?) {
            return Ok(None);
        }
        Self::build(&snapshot, &archive).map(Some)
    }

    /// Open the query for an exact graph/archive pair.
    pub fn from_snapshot(
        snapshot: &SnapshotNodeStore,
        archive: &CfgPdgArchiveMmap,
    ) -> Result<Self> {
        if archive.graph_digest() != Some(snapshot.content_digest()?) {
            return Err(Error::GraphError(
                "runtime reachability requires CFG/PDG for this graph revision".into(),
            ));
        }
        Self::build(snapshot, archive)
    }

    fn build(snapshot: &SnapshotNodeStore, archive: &CfgPdgArchiveMmap) -> Result<Self> {
        let mut graph = ReachabilityIndex::default();
        let go = go::GoIndex::build(snapshot, archive, &mut graph)?;
        Ok(Self { graph, go })
    }

    /// Use only when the caller boundary includes every callable supplier.
    pub fn with_complete_callers(mut self) -> Self {
        self.go = self.go.with_complete_callers();
        self
    }

    /// List possible invocation targets for a site identified by byte offset.
    pub fn invocation_candidates(&self, caller: Uuid, offset: u32) -> Vec<Uuid> {
        self.invocation_candidates_at(caller, offset)
            .unwrap_or_default()
    }

    /// List the indexed targets for an invocation, or return None when the
    /// current artifacts provide no evidence for that caller and offset.
    pub fn invocation_candidates_at(&self, caller: Uuid, offset: u32) -> Option<Vec<Uuid>> {
        self.invocation_at(caller, offset).map(|site| site.targets)
    }

    /// Resolve a source invocation and report whether it has structural dispatch evidence.
    pub fn invocation_at(&self, caller: Uuid, offset: u32) -> Option<InvocationCandidates> {
        self.go.invocation_at(caller, offset)
    }

    /// Assess whether any of the roots can reach the target.
    pub fn assess(&self, roots: &[Uuid], target: Uuid) -> ReachabilityAssessment {
        self.graph.assess(roots, target, self.go.query())
    }
}

#[cfg(test)]
#[path = "tests/reachability_tests.rs"]
mod tests;
