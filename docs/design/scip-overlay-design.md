# SCIP Overlay — Engineering Design

**Primary crates:** `rgctl-analysis`, `rgctl`  
**Related:** [tier-1 callable identity](tier1-callable-identity.md), [blast radius](blast-radius-design.md), [graph storage](../graph-storage-architecture.md)

## 1. System Overview & Data Flow

SCIP is an optional input, not a replacement for extraction. `rgctl discover . --scip <index.scip>` parses a standard SCIP protobuf index and merges compiler-exact `Calls` edges onto the tree-sitter graph.

```text
SCIP protobuf index
  -> GraphLocator (paths, definitions, callables)
  -> definition mapping (symbol -> node UUID)
  -> reference occurrences -> enclosing callable
  -> missing Calls edges inserted
  -> resolved_via=scip
  -> columnar snapshot rewrite
```

The overlay is opt-in so normal discovery does not pay the parse or lookup cost.

## 2. Algorithm

1. Read and parse the `.scip` protobuf.
2. Normalize repository-relative paths: strip `file://`, `./`, trailing slashes, and convert `\` to `/`.
3. Build a `GraphLocator` over existing graph nodes:
   - callable nodes by file basename and span;
   - definitions by file basename and symbol name.
4. Map definition occurrences to graph node UUIDs.
5. Map `SymbolInformation` entries that name in-document definitions.
6. For each non-definition occurrence:
   - resolve the referenced symbol to a target node;
   - find the enclosing callable at the occurrence line;
   - skip self-edges and duplicate `(from, to)` pairs;
   - if a `Calls` edge already exists, keep it;
   - otherwise insert `Calls` with `resolved_via=scip`, `callee`, and `call_site_line`.
7. Return stats: documents processed, definitions mapped, calls added.

SCIP definitions are matched to existing nodes; the overlay does not create arbitrary new symbols from SCIP metadata.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Input | `.scip` protobuf index |
| Graph mutation | Missing/ambiguous `Calls` edges only |
| Edge provenance | `resolved_via=scip` |
| Edge properties | `callee`, `call_site_line` |
| Stats | `documents`, `definitions_mapped`, `calls_added` |
| Persisted output | Rewritten `.rgctl/graph.snapshot.bin` |

## 4. CLI Contract & Implementation Map

```bash
rgctl discover . --scip path/to/index.scip
rgctl status
```

| Component | Source |
|---|---|
| SCIP parse and overlay | `crates/rgctl-analysis/src/scip_overlay.rs` |
| Discovery integration | `src/cli/discover_impl.rs` |
| Stable identity / graph schema | `crates/rgctl-graph/src/stable_key.rs`, `schema.rs` |

## 5. Limits & Boundaries

- **Calls only.** The overlay does not add type, inheritance, route, or data-flow edges.
- **Indexer-dependent.** Coverage and symbol quality depend on the external SCIP indexer.
- **Path-sensitive.** The graph and index must agree on repository-relative paths.
- **Not an execution proof.** A compiler-resolved call still needs blast radius, tests, and human review.
- **Ambiguity stays ambiguous.** The overlay does not guess when a symbol cannot be mapped.

## 6. Validation

Unit tests cover cross-file absolute/relative path mapping, SCIP symbol display names, duplicate suppression, and overlay stats. Validate on a real repository by comparing `calls_added` and spot-checking `resolved_via=scip` edges in `rgctl -f json callers` output.

## Related

- [Callable identity](tier1-callable-identity.md)
- [Blast radius](blast-radius-design.md)
- [Taint and vulnerability reachability](taint-analysis-design.md)
