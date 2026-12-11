# Dependency Cycles & Impact Radius — Engineering Design

**Primary crates:** `rgctl-analysis`, `rgctl`  
**Computed by:** discovery analytics; reported in discovery output

## 1. System Overview & Data Flow

Dependency-cycle analysis is a second SCC pass over the typed dependency topology. It answers “which declarations are circularly dependent?” and “what is the reverse impact radius?” without materializing a full graph.

```text
Typed topology (PetGraphView / StructuralTopology)
  -> Kosaraju SCC over dependency edges
  -> cyclic component filter
  -> reverse BFS impact radius
  -> discovery report + status
```

## 2. Algorithm

1. Build a `PetGraphView` over the typed topology.
2. Run Kosaraju SCC (`kosaraju_scc_all`).
3. Keep components with more than one member.
4. Keep only components that contain at least one internal `Calls` edge; unrelated same-component nodes are not reported as a dependency cycle.
5. Emit component UUIDs and readable names.
6. For impact radius, run a reverse BFS from a source over dependency edges with a bounded `TraversalConfig`.

The blast-radius engine has a separate, larger SCC pass optimized for reachability; dependency-cycle reporting is the cheaper analytics pass.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Input | current typed graph / topology |
| Output | `CircularDependency { nodes, names }` |
| Impact result | source, affected nodes/names, max depth |
| Discovery output | circular-dependency count |
| Persistence | analysis results / status, not a dedicated cycle file |

## 4. CLI Contract & Implementation Map

```bash
rgctl discover .
rgctl status
```

There is no standalone `rgctl cycles` command; cycle reporting is part of discovery analytics.

| Component | Source |
|---|---|
| Cycle detection / impact | `crates/rgctl-analysis/src/dependency.rs` |
| Topology / Kosaraju | `crates/rgctl-analysis/src/structural_topology.rs` |
| Discovery integration | `src/cli/discover_impl.rs` |

## 5. Limits & Boundaries

- On graphs at or above 500k nodes, discovery skips the explicit cycle list because the blast-radius SCC passes already cover cycles; the count/report may be absent.
- SCC membership is structural, not a runtime dependency proof.
- Reverse impact radius is bounded by traversal configuration.
- Cycles are reported as components, not a unique cycle ordering.
- Dynamic imports/reflection may hide a dependency edge.

## 6. Validation

Unit tests cover Tarjan/Kosaraju-style component detection, component filtering, and reverse BFS impact. Fixture discovery output verifies cycle counts. Compare a reported cycle with `callers`/`blast-radius` evidence before treating it as an actionable architecture defect.

## Related

- [SCC condensation](blast-radius-design.md)
- [Analysis architecture](../analysis-architecture.md)
- [CSR topology](csr-topology-architecture.md)
