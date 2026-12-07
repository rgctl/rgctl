# Conservative runtime reachability

> Let A be the combined source graph, CFG and PDG for a declared boundary B.
> For bodies X and Y in B, if A has no
> candidate path from X to Y, then Y is unreachable from X within B.

This is the claim to establish for each language implementation. The generic
argument below reduces it to obligations about individual invocations, body
identity, and graph persistence. The [Go audit](languages/go.md) identifies
obligations that remain open. A candidate path means Y may be reached.

## 1. What the boundary defines

B records the input source and dependency revisions, the source files selected,
the admitted builds and language/runtime versions, and the extraction settings.
Its body inventory D comes from those inputs under the language semantics.
D includes required anonymous and initialization bodies. A parse failure or
missing graph node cannot remove a body from D. Closure instances and generic
instantiations may share a source identity if every possible invocation is
preserved. A finite source inventory bounds the number of candidate source
bodies even when an execution creates arbitrarily many callable values.

For each execution τ admitted by B, consider its activation occurrences. Let
Eτ contain (a,b) when occurrence a directly invokes or initiates occurrence b.
The language instance specifies that origin for delayed, concurrent and implicit
invocations. Input receipt and shared-state influence alone do not create such
an edge. Let Vτ,B contain the occurrences with body identities in D. Define

```text
Stepsτ,B = Eτ ∩ (Vτ,B × Vτ,B)
RuntimeReach(B) = union over τ of { (body(a), body(b)) | a (Stepsτ,B)* b }
```

The closure is on the included occurrences and includes their empty paths.
Projecting to body identities afterwards keeps two activations of the same
function from manufacturing a concrete execution chain. Each witness in an
infinite execution still has finite path length.

For example, let an omitted dependency invoke Y on behalf of X. The steps
X → dependency → Y disappear when the boundary selects only application source.
If the dependency instead returns a callable and X invokes Y, the step X → Y
belongs to the application boundary. The source of the value can affect which
targets the language rule must include. Adding the dependency to the boundary
also brings its own invocation steps into scope.

## 2. What a candidate path means

Let α map each body identity to its node in A. Let R be the candidate step
relation published with the graph interpretation. A path is any finite sequence
of those steps, including the empty path. The [Go audit](languages/go.md) follows
Calls forward and Overrides backward and adds invocation steps from the procedural analysis. The base graph records source relationships. Absence of a base path alone gives no exclusion. For example, a
single interface invocation can have a two-step representation.

```text
caller --Calls--> interface method --reverse Overrides--> implementation body
```

A type-level Implements relation identifies a conforming type. Additional
evidence links a method invocation to its possible bodies. For a call <code>Invoke(Save)</code> whose body executes <code>f()</code>, the base Calls edge enters Invoke. The supplied callable value reaches the formal f. Invoking that value contributes a candidate step from Invoke to Save in A. Passing Save alone contributes no such step. Ordinary PDG dependencies do not constitute invocation steps. Missing or stale procedural evidence, including after a merge, leaves the affected absence unknown. The interpretation must specify which typed edges participate and in which direction.

## 3. Language and graph obligations

| ID | What must be shown |
| --- | --- |
| S1 | **Inventory and identity.** Map every required body in each admitted build to its graph identity, including the requested endpoints. Preserve the identity used for the caller and callee across extraction stages. |
| S2 | **Invocation cases.** Classify every included direct invocation under a language or runtime rule. Include implicit activations as well as syntactic calls. |
| S3 | **Candidate generation.** For each case, derive the candidate targets from its semantics. Show that every permitted included target gives a graph path from the caller, including targets that were never exercised in a fixture. |
| S4 | **Boundary application.** Use the declared input inventory when selecting invocation steps. For a call made by an included body, account for any externally supplied value that can select an included target. |
| S5 | **Preservation.** For the declared revision, required candidate paths and body mappings survive construction, spill, serialization, reload, cache reuse and merge. After a source edit, cover the invocations of the new revision. |

S3 requires an argument specific to each invocation mechanism. For instance,
Go interface dispatch needs a method-selection argument, and reflection needs
an argument for each supported selection and activation operation. Enumerating
source bodies by itself establishes a finite universe. A fallback that admits
all of D covers an unknown in-scope callee at the cost of precision.

## 4. Proof

**L1. One invocation.** Fix an execution and an edge (a,b) in Stepsτ,B. S4
selects this edge and S1 supplies the identities of both bodies. S2 supplies the
applicable case. Its S3 argument yields a candidate path from α(body(a)) to
α(body(b)). Proving S2 and each S3 case is the work of the language instance.

**L2. Composition.** Induct on the length of a witness in (Stepsτ,B)*. At
length zero, the empty graph path suffices. For a longer witness, the induction
hypothesis gives the path to the penultimate occurrence. L1 gives a path for
the final invocation. S1 identifies the common endpoint, so the paths concatenate.

**L3. Persistence.** For each graph transformation, take a body-preserving
mapping h under which every required step u → v has a path h(u) →* h(v) in the
result. Substituting these paths for successive steps preserves a whole path by
induction on its length. S5 requires this property, or an independent proof of
candidate inclusion in the transformed graph. For a revision-changing update,
apply this argument to the obligations of the new revision. Retain required
paths for unchanged transfers and establish the revised transfers using L1.
A removed invocation imposes no path obligation in the new revision. Reuse of
a cached rule result requires the same relevant inputs and extraction semantics.
If a failed extraction loses a required body or target, S1 or S3 remains open.

**T1. Exclusion.** Suppose Y were reachable from X within B. By definition
some admitted execution supplies a witness. L2 represents it and L3 preserves
the path in A. This contradicts the absence of a candidate path, proving the
stated implication. The proof uses S1–S5. A language with an open obligation
cannot yet apply it to the affected graph. Extra candidate paths preserve the
implication, so a positive path alone gives no execution witness.

**Corollary for a starting set.** Let S be any set of included bodies, such as
all bodies in the application source. The candidate targets of S are the union
of the candidate targets of its members. If Y is absent from that union, T1
excludes Y from every member of S. Removing a body from S still permits paths
through it from a retained root. The caller chooses S.

**T2. Build families.** Every concrete witness belongs to a single admitted
build. Apply L1–L3 there and embed its candidate path into the common graph
under that build's identity mapping. Taking the union covers all admitted
builds. Dropping build conditions can add infeasible paths. Omitting a valid
build leaves its cases open.

## 5. Conformance evidence

The default [snapshot tests](../../tests/support/reachability_snapshots.rs) write
and reopen columnar graphs. They check the interpretation used by this proof.
Snapshot provenance, such as a consumer-facing record of the inputs and build
settings used, is a separate UX concern. The theorem takes A and B as given.
An implementation must process the declared inputs correctly.

The independent oracles are source declarations and call inventories for the
source fixtures, and mathematical relations supplied before serialization for
the finite graph tests. Run them with
`cargo test --test runtime_reachability_conformance`.

| Obligation | What the tests check on the graph | Limit of the evidence |
| --- | --- | --- |
| S1 | The [Go oracle](../../tests/fixtures/runtime_reachability/go/oracle/main.go) inventories named declarations, function literals and fixture package initializers. Across 29 Go configurations, 140 identity checks match their source locations. Snapshot tests exercise ambiguous names and absent endpoints. | The Go fixtures include package-level literals and duplicate init names. Compiler-generated and runtime activation identities remain open. |
| S2, S3, L1 | Real direct calls across packages and interface calls through reversed Overrides reach their expected bodies, including an unused conformer. Every decodable edge kind has a projection and direction test. The Go audit also exercises callbacks, reflection and embedded-interface delegation. | The [Go audit](languages/go.md) lists the exercised cases and remaining language-wide assumptions. |
| S4 | Rebuild the same application with and without its dependency, check body membership, and exercise every subset of its three application roots against every dependency target. A second fixture distinguishes an external callback from a local call to an externally returned function. | Choosing the starting set and admitting builds are caller inputs. |
| L2, T1 | Enumerate all 512 directed relations on three labeled bodies, including self-calls. Reopen each snapshot and compare all eight starting sets and all three targets with an independent matrix closure. For each candidate graph, check the implication for every concrete step relation satisfying L1. A separate fixture maps two activation occurrences to the same body. | Exhaustive for this finite model. The induction in section 4 supplies the arbitrary-length argument. |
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

## 6. Language-instance template and proof maintenance

Every language instance must publish: version and build boundary; executable
identity rules; an exhaustive semantic execution-rule inventory; candidate rules
and local inclusion arguments; boundary definition and limitations; implementation
locations; tests and observed gaps; preservation evidence; and a certification
status. Structural-only languages need their own execution scope rather than a
nominal procedural-language pass.

Keep semantic obligations distinct from syntax variants and framework catalog
entries. A new grammar node, runtime/library convention, dependency mode, summary,
source identity rule, or graph transformation triggers review of the affected
obligations. A future machine-checked model would add assurance about the theorem;
connecting the Rust implementation to that model remains an additional obligation.

This is a handwritten conditional proof. It does not mechanically verify the Go
specification, the Rust implementation, Go's compiler, or the conformance oracle.
The trusted components and unproved premises remain visible.

## References

- [Cousot and Cousot, POPL 1977](https://www.di.ens.fr/~cousot/COUSOTpapers/POPL77.shtml): foundation for conservative abstract semantics. T1 above is the specific path-inclusion argument used here, not a claim that citing abstract interpretation proves rgctl sound.
- [Go specification](https://go.dev/ref/spec): authority for the Go language instance.
- [Go reflection](https://pkg.go.dev/reflect): authority for reflection summaries.
- [Go build constraints](https://pkg.go.dev/cmd/go#hdr-Build_constraints): authority for the admitted build-family boundary.
