# Runtime reachability in rgctl

The language-independent theorem and its premises S1–S5 live in
`ckg-correctness/spec/proofs/runtime-reachability.md`. The
[conformance pin](../../tests/conformance/README.md) identifies the revision
used by this branch. This document describes how rgctl interprets its graph
and which premises its tests exercise. The [Go audit](languages/go.md)
records the current evidence and open obligations.

## Candidate paths in the combined graph

Let A be the combined source graph, CFG and PDG for the declared boundary. Let α map each body identity to its node in A. Let R be the candidate step
relation published with the graph interpretation. A path is any finite sequence
of those steps, including the empty path. The [Go audit](languages/go.md) follows
Calls forward and Overrides backward and adds invocation steps from the procedural analysis. The base graph records source relationships. Absence of a base path alone gives no exclusion. For example, a
single interface invocation can have a two-step representation.

```text
caller --Calls--> interface method --reverse Overrides--> implementation body
```

A type-level Implements relation identifies a conforming type. Additional
evidence links a method invocation to its possible bodies. For a call `Invoke(Save)` whose body executes `f()`, the base Calls edge enters Invoke. The supplied callable value reaches the formal f. Invoking that value contributes a candidate step from Invoke to Save in A. Passing Save alone contributes no such step. Ordinary PDG dependencies do not constitute invocation steps. Missing or stale procedural evidence, including after a merge, leaves the affected absence unknown. The interpretation must specify which typed edges participate and in which direction.

## Conformance evidence

The default [snapshot tests](../../tests/support/reachability_snapshots.rs) write
and reopen columnar graphs. They check the interpretation used by this proof.
Snapshot provenance, such as a consumer-facing record of the inputs and build
settings used, is a separate UX concern. The theorem takes A and B as given.
An implementation must process the declared inputs correctly.

The independent oracles are source declarations and call inventories for the
source fixtures, and mathematical relations supplied before serialization for
the finite graph tests. Run them with
`cargo test --test cli_contracts runtime_reachability_conformance::`.

| Obligation | What the tests check on the graph | Limit of the evidence |
| --- | --- | --- |
| S1 | The [Go oracle](../../tests/conformance/cpg-conformance/toolchains/go/oracle/main.go) inventories named declarations, function literals and fixture package initializers. Across 29 Go configurations, 140 identity checks match their source locations. Snapshot tests exercise ambiguous names and absent endpoints. | The Go fixtures include package-level literals and duplicate init names. Compiler-generated and runtime activation identities remain open. |
| S2, S3, L1 | Real direct calls across packages and interface calls through reversed Overrides reach their expected bodies, including an unused conformer. Every decodable edge kind has a projection and direction test. The Go audit also exercises callbacks, reflection and embedded-interface delegation. | The [Go audit](languages/go.md) lists the exercised cases and remaining language-wide assumptions. |
| S4 | Rebuild the same application with and without its dependency, check body membership, and exercise every subset of its three application roots against every dependency target. A second fixture distinguishes an external callback from a local call to an externally returned function. | Choosing the starting set and admitting builds are caller inputs. |
| L2, T1 | Enumerate all 512 directed relations on three labeled bodies, including self-calls. Reopen each snapshot and compare all eight starting sets and all three targets with an independent matrix closure. For each candidate graph, check the implication for every concrete step relation satisfying L1. A separate fixture maps two activation occurrences to the same body. | Exhaustive for this finite model. The induction in the upstream proof supplies the arbitrary-length argument. |
| S5, L3 | Compare graph edges and identities across spill and in-memory extraction, serial and parallel runs, cache reuse and source edits. Exercise the incremental updater against clean extraction, delta compaction against full snapshots, and repository merge after identity remapping. | The merge regressions cover colliding input IDs, parked callers, shared routes and nested source paths. Update tests check the graph against a clean extract after a caller or callee edit. These cases exercise the implementation of L3. |
| S1, S5 | Check independent source hashes and a populated cache. Edit the source, rebuild with the cache, and compare with cache-disabled extraction. Exercise a declared but unreadable input and decline an exclusion between two present bodies when coverage is incomplete. | Snapshot structure and successful reads alone cannot certify language-rule coverage, parser diagnostics or limit handling. |
| T2 | Check path embeddings from two fixed platform inventories into their combined source graph. A second test persists a union whose cross-build path is infeasible in either individual build. | Exercises a declared build family. General discovery of all admissible configurations is a separate obligation. |

For merge, identify an input body by (input repository, local ID). Its map h
takes that ID directly to the final namespaced node or canonical route. Both
endpoints of each input edge use the same repository map, as do the caller and
stub IDs of a parked relation. Deduplicating an identical mapped edge preserves
its path. When an imported receiver call has a declared owner and exact overload
evidence, the parked call carries its qualified method and discriminator into
merge. An unmatched or ambiguous key leaves that call unresolved.
Repositories with the same basename receive distinct namespace labels
in path order (for example, `lib` and `lib-2`). For module-qualified calls,
cold extraction and incremental extraction
need the same source-root context. A regression edits an imported call and
compares its updated candidate edges and body IDs with a clean extraction.

Current implementation points that need evidence:

- `rgctl-plugin-api::CallBinding` and `Relation.indirect_call` distinguish invocation
  evidence from authorized declaration binding.
- `rgctl-extraction::GraphBuilder::resolve_bound_call_target` returns no target for
  indirect/unresolved calls. That is not a complete conservative candidate policy.
- Graph commit withholds those target edges. `callable_resolution.json` has a count
  and at most 1,024 samples; sampling does not certify per-site coverage.
- `EdgeType::is_call_traversal`, call graph construction, and blast-radius SCCs
  currently traverse Calls. Their result does not acquire this proof simply because
  Implements/Overrides facts exist elsewhere in the snapshot.
- Snapshot, metamorphic, identity, and MRO tests provide valuable preservation and
  extraction evidence. None currently establishes all of S1–S5 for Go or Tier 1.

Completion is tracked per obligation and language. No percentage score, AST
handler coverage grade, fixture count, or generic theorem alone certifies a language.
The initial audit leaves unsupported rules unproved and records the required work.
