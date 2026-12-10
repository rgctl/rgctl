//! Runtime call-path assessments over a graph snapshot and its procedural evidence.
use std::path::Path;

use rgctl_error::{Error, Result};
use rgctl_graph::{
    SnapshotNodeStore,
    schema::{EdgeType, NodeType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::cfg_pdg_archive::CfgPdgArchiveMmap;

/// Evidence in the combined projection. Exclusion requires complete coverage
/// for the selected roots.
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
pub trait ReachabilityLanguage {
    /// Whether the target is covered by this traversal’s evidence.
    fn can_exclude_target(&self, target: Uuid) -> bool;

    /// Append possible language-specific successors and report whether this
    /// body's invocations are fully covered, including the indexed edges.
    fn extend_candidates(&mut self, body: Uuid, pending: &mut Vec<Uuid>) -> bool;
}

/// Invocation evidence supplied by an implementation at the query boundary.
///
/// The provider builds its indexes once and lends them to each traversal.
pub trait InvocationProvider: Sized {
    /// Build the provider and populate the shared projection from indexed facts.
    fn build(
        snapshot: &SnapshotNodeStore,
        archive: &CfgPdgArchiveMmap,
        graph: &mut ReachabilityIndex,
    ) -> Result<Self>;

    /// Select a caller boundary whose suppliers are known to be complete.
    fn with_complete_callers(self) -> Self {
        self
    }

    /// Query one invocation using its native source offset.
    fn invocation_at(&self, caller: Uuid, offset: u32) -> Option<InvocationCandidates>;

    /// Start a traversal that borrows the provider's indexes.
    fn query(&self) -> impl ReachabilityLanguage + '_;
}

/// Shared projection of callable bodies and stored invocation edges.
#[derive(Default)]
pub struct ReachabilityIndex {
    bodies: FxHashSet<Uuid>,
    steps: FxHashMap<Uuid, Vec<Uuid>>,
}

impl ReachabilityIndex {
    /// Register a body in the indexed boundary.
    pub fn record_body(&mut self, body: Uuid) {
        self.bodies.insert(body);
    }

    /// Check whether a body is part of the indexed boundary.
    pub fn contains_body(&self, body: Uuid) -> bool {
        self.bodies.contains(&body)
    }

    /// Project a stored graph edge onto its invocation direction.
    pub fn record_edge(&mut self, from: Uuid, to: Uuid, kind: EdgeType) {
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
pub struct RuntimeReachability<P: InvocationProvider = IndexedInvocations> {
    graph: ReachabilityIndex,
    provider: P,
}

impl<P: InvocationProvider> RuntimeReachability<P> {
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
        let provider = P::build(snapshot, archive, &mut graph)?;
        Ok(Self { graph, provider })
    }

    /// Use only when the caller boundary includes every callable supplier.
    pub fn with_complete_callers(mut self) -> Self {
        self.provider = self.provider.with_complete_callers();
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
        self.provider.invocation_at(caller, offset)
    }

    /// Assess whether any of the roots can reach the target.
    pub fn assess(&self, roots: &[Uuid], target: Uuid) -> ReachabilityAssessment {
        self.graph.assess(roots, target, self.provider.query())
    }
}

/// Query stored invocation edges when there is no procedural provider.
/// Stored edges can support candidates, but cannot establish coverage or sites.
pub struct IndexedInvocations;

impl InvocationProvider for IndexedInvocations {
    fn build(
        snapshot: &SnapshotNodeStore,
        _archive: &CfgPdgArchiveMmap,
        graph: &mut ReachabilityIndex,
    ) -> Result<Self> {
        let col = snapshot.columnar().ok_or_else(|| {
            Error::GraphError("runtime reachability requires a columnar snapshot".into())
        })?;
        for row in 0..col.node_count() {
            if col.node_type_at(row)? == NodeType::Function
                || col.node_is_package_initializer_at(row)?
            {
                graph.record_body(col.node_id_at(row)?);
            }
        }
        snapshot.for_each_edge(|from, to, kind| {
            if matches!(kind, EdgeType::Calls | EdgeType::Overrides)
                && graph.contains_body(from)
                && graph.contains_body(to)
            {
                graph.record_edge(from, to, kind);
            }
            Ok(())
        })?;
        Ok(Self)
    }

    fn invocation_at(&self, _caller: Uuid, _offset: u32) -> Option<InvocationCandidates> {
        None
    }

    fn query(&self) -> impl ReachabilityLanguage + '_ {
        Self
    }
}

impl ReachabilityLanguage for IndexedInvocations {
    fn can_exclude_target(&self, _target: Uuid) -> bool {
        false
    }

    fn extend_candidates(&mut self, _body: Uuid, _pending: &mut Vec<Uuid>) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "tests/reachability_tests.rs"]
mod tests;
