//! Runtime call-path assessments over a graph snapshot and its procedural evidence.
use std::path::Path;

use rgctl_error::{Error, Result};
use rgctl_graph::{SnapshotNodeStore, schema::EdgeType};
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
///
/// Uses dense `u32` body IDs and compact CSR adjacency (`4 B/edge`) instead of
/// `FxHashMap<Uuid, Vec<Uuid>>` to cut RSS by ~4–8× and avoid per-caller heap allocations.
#[derive(Default)]
pub struct ReachabilityIndex {
    bodies: Vec<Uuid>,
    body_ids: FxHashMap<Uuid, u32>,
    pending_edges: Vec<(u32, u32)>,
    csr_offsets: Vec<u32>,
    csr_targets: Vec<u32>,
    finalized: bool,
}

impl ReachabilityIndex {
    /// Register a body in the indexed boundary.
    pub fn record_body(&mut self, body: Uuid) {
        if self.body_ids.contains_key(&body) {
            return;
        }
        let id = self.bodies.len() as u32;
        self.bodies.push(body);
        self.body_ids.insert(body, id);
        self.finalized = false;
    }

    /// Check whether a body is part of the indexed boundary.
    pub fn contains_body(&self, body: Uuid) -> bool {
        self.body_ids.contains_key(&body)
    }

    /// Project a stored graph edge onto its invocation direction.
    pub fn record_edge(&mut self, from: Uuid, to: Uuid, kind: EdgeType) {
        let (caller, callee) = match kind {
            EdgeType::Calls => (from, to),
            EdgeType::Overrides => (to, from),
            _ => return,
        };
        if let (Some(&c_id), Some(&t_id)) = (self.body_ids.get(&caller), self.body_ids.get(&callee))
        {
            self.pending_edges.push((c_id, t_id));
            self.finalized = false;
        }
    }

    fn finalize(&mut self) {
        if self.finalized {
            return;
        }
        let mut edges = std::mem::take(&mut self.pending_edges);
        edges.sort_unstable();
        edges.dedup();
        let n = self.bodies.len();
        self.csr_offsets.clear();
        self.csr_offsets.resize(n + 1, 0);
        for &(caller, _) in &edges {
            self.csr_offsets[caller as usize + 1] += 1;
        }
        for i in 1..=n {
            self.csr_offsets[i] += self.csr_offsets[i - 1];
        }
        self.csr_targets = edges.into_iter().map(|(_, callee)| callee).collect();
        self.finalized = true;
    }

    fn assess(
        &self,
        roots: &[Uuid],
        target: Uuid,
        mut language: impl ReachabilityLanguage,
    ) -> ReachabilityAssessment {
        let Some(&target_id) = self.body_ids.get(&target) else {
            return ReachabilityAssessment::Unknown;
        };

        let mut complete = !roots.is_empty() && language.can_exclude_target(target);
        let mut pending: Vec<Uuid> = roots.to_vec();
        let mut visited_bits = vec![0u64; self.bodies.len().div_ceil(64)];
        let mut visited_unknown: FxHashSet<Uuid> = FxHashSet::default();
        while let Some(body) = pending.pop() {
            if body == target {
                return ReachabilityAssessment::Candidate;
            }
            let Some(&body_id) = self.body_ids.get(&body) else {
                if visited_unknown.insert(body) {
                    complete = false;
                }
                continue;
            };
            let idx = body_id as usize;
            let word = &mut visited_bits[idx / 64];
            let mask = 1u64 << (idx % 64);
            if (*word & mask) != 0 {
                continue;
            }
            *word |= mask;
            if self.finalized {
                let start = self.csr_offsets[idx] as usize;
                let end = self.csr_offsets[idx + 1] as usize;
                for &callee_id in &self.csr_targets[start..end] {
                    if callee_id == target_id {
                        return ReachabilityAssessment::Candidate;
                    }
                    let c_idx = callee_id as usize;
                    if (visited_bits[c_idx / 64] & (1u64 << (c_idx % 64))) == 0 {
                        pending.push(self.bodies[c_idx]);
                    }
                }
            } else {
                for &(c, t) in &self.pending_edges {
                    if c == body_id {
                        pending.push(self.bodies[t as usize]);
                    }
                }
            }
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
        let archive = match CfgPdgArchiveMmap::open_if_exists(repo) {
            Ok(Some(archive)) => archive,
            Ok(None) | Err(Error::SerdeError(_)) => return Ok(None),
            Err(err) => return Err(err),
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
        graph.finalize();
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

impl RuntimeReachability<IndexedInvocations> {
    /// Assess stored-edge reachability directly over the mmap'd CSR without
    /// materializing the full repository graph into memory (`P5` / `P8`).
    ///
    /// A missing, digest-stale, or version-stale `cfg_pdg.archive.bin` leaves
    /// runtime reachability unavailable and returns [`ReachabilityAssessment::Unknown`].
    pub fn assess_indexed(
        repo: &Path,
        roots: &[Uuid],
        target: Uuid,
    ) -> Result<ReachabilityAssessment> {
        let snapshot = SnapshotNodeStore::open_from_repo(repo)?;
        let archive = match CfgPdgArchiveMmap::open_if_exists(repo) {
            Ok(Some(archive)) => archive,
            Ok(None) | Err(Error::SerdeError(_)) => return Ok(ReachabilityAssessment::Unknown),
            Err(err) => return Err(err),
        };
        if archive.graph_digest() != Some(snapshot.content_digest()?) {
            return Ok(ReachabilityAssessment::Unknown);
        }
        let Some(col) = snapshot.columnar() else {
            return Self::from_snapshot(&snapshot, &archive).map(|q| q.assess(roots, target));
        };
        let Some(csr) = col.csr() else {
            return Self::from_snapshot(&snapshot, &archive).map(|q| q.assess(roots, target));
        };
        let Some(target_idx) = col.find_node_index(target) else {
            return Ok(ReachabilityAssessment::Unknown);
        };
        if !col.is_callable_body_at(target_idx)? {
            return Ok(ReachabilityAssessment::Unknown);
        }
        let target_u32 = target_idx as u32;
        let mut visited = FxHashSet::default();
        let mut pending: Vec<u32> = Vec::with_capacity(roots.len());
        for &root in roots {
            if let Some(idx) = col.find_node_index(root) {
                let idx_u32 = idx as u32;
                if idx_u32 == target_u32 {
                    return Ok(ReachabilityAssessment::Candidate);
                }
                if col.is_callable_body_at(idx)? && visited.insert(idx_u32) {
                    pending.push(idx_u32);
                }
            }
        }
        while let Some(body) = pending.pop() {
            for &callee in csr.out_neighbors_of_type(body, EdgeType::Calls) {
                if callee == target_u32 {
                    return Ok(ReachabilityAssessment::Candidate);
                }
                if !visited.contains(&callee) && col.is_callable_body_at(callee as usize)? {
                    visited.insert(callee);
                    pending.push(callee);
                }
            }
            for &impl_id in csr.in_neighbors_of_type(body, EdgeType::Overrides) {
                if impl_id == target_u32 {
                    return Ok(ReachabilityAssessment::Candidate);
                }
                if !visited.contains(&impl_id) && col.is_callable_body_at(impl_id as usize)? {
                    visited.insert(impl_id);
                    pending.push(impl_id);
                }
            }
        }
        Ok(ReachabilityAssessment::Unknown)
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
        let est_bodies = col.node_count() / 8;
        graph.bodies.reserve(est_bodies);
        graph.body_ids.reserve(est_bodies);
        for row in 0..col.node_count() {
            if col.is_callable_body_at(row)? {
                graph.record_body(col.node_id_at(row)?);
            }
        }
        snapshot.for_each_edge(|from, to, kind| {
            if matches!(kind, EdgeType::Calls | EdgeType::Overrides) {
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
