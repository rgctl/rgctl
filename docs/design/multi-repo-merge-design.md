# Multi-Repo Merge & Parked Relations — Engineering Design

**Primary crates:** `rgctl-extraction`, `rgctl-graph`, `rgctl`  
**CLI:** `rgctl merge`

## 1. System Overview & Data Flow

Merge builds one columnar snapshot from multiple already-indexed repositories. It is not a source build or whole-program link step.

```text
repo A snapshot + parked relations
repo B snapshot + parked relations
  -> namespace nodes by repository
  -> deduplicate routes
  -> remap IDs
  -> build cross-repo export index
  -> resolve parked relations
  -> prune rewired external stubs
  -> write merged snapshot
```

## 2. Algorithm

1. Open each input repository's `.rgctl/graph.snapshot.bin` and `parked_relations.bin`.
2. Namespace node IDs and paths by repository.
3. Deduplicate route nodes by route qualified name; map duplicate IDs to one canonical node.
4. Remap edges and parked relation endpoints.
5. Build a cross-repo export index:
   - exact qualified name;
   - route name;
   - simple name + module path.
6. Resolve each parked relation:
   - unique candidate → insert cross-repo edge;
   - ambiguous/tied → skip and count;
   - unresolved → keep explicit.
7. On resolution, remove the old edge to the external stub and rewire to the target.
8. Prune external stubs only when their remaining non-containment degree reaches zero.
9. Write the merged snapshot and return `MergeReport`.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Inputs | one or more indexed repo roots |
| Input artifacts | `graph.snapshot.bin`, `parked_relations.bin` |
| Output | merged columnar snapshot under the output repo `.rgctl/` |
| Report | repos, nodes, edges, parked evaluated, resolved, stubs rewired, ambiguous skipped |

## 4. CLI Contract & Implementation Map

```bash
rgctl merge repo-a repo-b repo-c
```

| Component | Source |
|---|---|
| Merge | `crates/rgctl-extraction/src/merge.rs` |
| Parked relations | `crates/rgctl-extraction/src/parked_relations.rs` |
| Stable identity | `crates/rgctl-graph/src/stable_key.rs` |
| Snapshot write | `crates/rgctl-graph/src/columnar_snapshot.rs` |

## 5. Limits & Boundaries

- Merge does not index source; each repository must be discovered first.
- Ambiguous candidates are skipped rather than guessed.
- External systems outside all inputs remain unresolved.
- Duplicate/route dedup depends on consistent route qualified names.
- A merged graph is not proof of runtime topology.

## 6. Validation

Tests cover three-repo merge, tier-2 imports, ambiguous parked relations, route deduplication, stub rewiring, and end-to-end Java/Rust parked relations. Inspect `MergeReport.ambiguous_skipped` before trusting cross-repo edges.

## Related

- [Analysis architecture](../analysis-architecture.md)
- [Graph storage](../graph-storage-architecture.md)
- [SCIP overlay](scip-overlay-design.md)
