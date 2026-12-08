# Go instance of conservative runtime reachability

Status: **not certified**. The [generic theorem](../runtime-reachability.md) is
conditional; the current Go adapter does not yet establish all of its premises.
This document defines the obligations and the independent inclusion audit.
A fixture pass is not promoted to a language-wide guarantee.

## Boundary and candidate interpretation

The audit uses small Go programs and local multi-package modules. Each native fixture
runs with the same build selection used by its type checker. Two additional fixtures
cross-compile a platform-specific factory for Linux/amd64 and Windows/arm64. Go's installed toolchain supplies the independent
`go/types` oracle and executes runtime witnesses. Toolchain version is included
in audit output. Stdlib behavior is not certified by the fixture; formatting used
for witness output is instrumentation, not a proof of the fmt package.

The snapshot uses an explicit source inventory. In the boundary fixture,
`dependency.go` executes but is omitted from graph creation. Its call to
`Target` witnesses a chain outside the application boundary. It also supplies
`ReturnedTarget` as a function value. The application invokes that value, so
the audit requires a path from `Invoke` to `ReturnedTarget`.

The audit combines **Calls forward and Overrides backward** from the base snapshot with callable invocations from its matching CFG/PDG revision. It checks three relationships independently. A caller must reach every
required body for its invocation. Each interface method must also reach its possible
implementations when used as a starting node. Each concrete conformer must have a
typed Implements edge to its interface. An extra execution candidate is allowed.

The initiating source body owns a reflected invocation, a goroutine launch, or
a deferred call in these fixtures. A closure owns invocations in its body.
For package startup, each explicit init declaration and the initializer of a
package variable are separate origins. The audit anchors them to source and
checks their outgoing calls. In the iterator fixture, Sequence invokes the
compiler-supplied yield function, whose loop body invokes Visit. The path
obligation from Sequence to Visit permits different representations of yield.
In the timer fixture, Tick enters via the omitted standard library. Its outgoing
path to the included registry dispatcher and the dispatcher's path to the
registered handler are both in scope. [Go initialization and range semantics](https://go.dev/ref/spec).

A source inventory can omit a caller from the same Go package, even in
`package main`. The combined query therefore admits unobserved arguments at
formal-parameter invocations by default. A consumer that establishes that its
boundary contains every caller supplying these values can select
`GoReachability::with_complete_callers()`. Other unknown value origins still
widen the candidate set. Both modes use the same stored graph and CFG/PDG.

## GO-I. Structural interface candidate lemma

For a fixed build, use (I,m) as the identity of a method contract. I is the
static interface through which selection occurs, and m has its Go method
identity and signature. Enumerate the concrete receiver types that can supply
that interface in the admitted executions, including conforming types with no
observed allocations as conservative candidates. Test value and pointer method sets separately.
For an unknown external receiver the language rule still owes coverage for any
included body it can select. A fallback may admit all included bodies.

For each conformer, follow the selector's promoted field path. A selection
ending in a concrete source implementation contributes its included body to
`Direct(I,m)`. A selection dispatched through an embedded interface field of
static type J contributes the contract (J,m) to `Delegate(I,m)`. Carry the
field's static interface even when it inherited m from another interface.
Compiler-generated wrappers need a justified mapping to these selection steps.
[Go method sets](https://go.dev/ref/spec#Method_sets) and
[selector rules](https://go.dev/ref/spec#Selectors).

Define targets by the **least fixed point** of the following equations over sets
of included bodies. Equivalently, follow zero or more delegation steps and take
the union of the direct bodies at every contract reached.

```text
Targets(I,m) = Direct(I,m) ∪ ⋃ { Targets(J,m) | (J,m) ∈ Delegate(I,m) }
```

**Local argument.** Consider a dispatch that enters an included implementation.
Its dynamic receiver implements the current interface. If selection ends at
that implementation, its body is in Direct. Otherwise selection proceeds via
the value stored in an embedded interface field. Its dynamic receiver implements
the field's interface, so the corresponding delegation step is present. Induction
on the number of delegations before entry puts the body in Targets(I,m).
A contract may recur along a finite successful selection. The fixed point
includes every exit to an implementation, even for such cycles. A panic before
method entry contributes no entered method body for that selection.
[Go interface implementation](https://go.dev/ref/spec#Implementing_an_interface).

For example, `Wrapper` embeds `Runner` and defines `Close`, satisfying
`type Service interface { Run(); Close() }`. Calling `Service.Run` can delegate through
`Runner.Run` and enter `A.Run` or `B.Run`. Neither A nor B needs a Close
method. A call to Run imposes no obligation for the caller to reach Close.

The lemma requires coverage of concrete types, promotions, named and alias types,
package-qualified methods, generic instantiations, generated wrappers and body
identities for the admitted build. A missing selection case leaves GO-I open.
The oracle checks package-scope named types, pointer method sets and concrete
generic instances found in the checked syntax. Local imports share go/types
package objects so private method identity includes the declaring package.
Method selections for generic receivers map to their source declaration. The
manifest pins instance-level receiver sets where distinct instantiations share
that declaration. [Go type checker selections](https://pkg.go.dev/go/types#Selection.Index).

## Go obligations and implementation map

| ID | Generic obligation | Required inclusion rule | Current evidence / remaining work |
| --- | --- | --- | --- |
| GO-I | S1-S3 | Include every interface method body selected by a conforming concrete type, including T/*T and promotions. | `crates/rgctl-lang-go/src/dispatch.rs` derives per-file method sets and structural Implements; global, non-struct, and identity completeness remain unproved. The independent oracle audits basic, pointer, uninstantiated, promoted, named non-struct, and split-file examples. |
| GO-F | S1-S3 | Include every function value reaching an invocation through parameters, returns, aliases, storage, channels, captures, and bound receivers. | Shared lexical callable helpers prove selected bindings; indirect calls are not a complete candidate graph. The audit checks parameters, returns, map and field storage, channel receipt, method values and rebinding of a captured function. |
| GO-R | S2-S3 | ValueOf, method/index selection, Call/CallSlice, MakeFunc, reflected storage, and Interface conversions preserve all possible underlying callable bodies and bound receivers. | Reflection tags and source calls do not supply these rules. The audit checks name and index selection, an unobserved legal name, CallSlice, MakeFunc, and reflected field updates followed by Interface and invocation. |
| GO-A | S1-S3 | Account for package initialization, go/defer, function iterators and their yield bodies, library callbacks, and runtime-registered activation. | Fixtures cover package variable initialization, distinct init declarations, go/defer, recovered reflection failure, iterator yield and a timer firing a local callback registry. |
| GO-B | S4 | Apply the source inventory to invocation steps. Include local calls through callable values supplied by unavailable code. | The audit runs the same program with the supplying file included and omitted. Including it adds the dependency caller’s own callback obligation. A second omitted provider returns an interface containing a typed nil pointer whose method the application enters. |
| GO-C | S1,T2 | Include every admitted build, with its versions, dependencies, filename constraints, tags, cgo mode, and package identity. | `go/types` validates the initial fixed fixture input. The audit compares two compiler-selected inventories under complementary build tags. A constrained generic call also exercises two concrete receiver types. The snapshot suite checks Linux and Windows file inventories and a direct imported-package fixture. The expanded audit checks CGO_ENABLED both ways and compiles two OS/architecture filename selections. General build coverage remains open. |
| GO-P | S5 | Preserve interpreted candidates and coverage through commit, snapshots, caches, incremental edits, merge, and concurrency/spill modes. | The snapshot suite exercises spill, cache, incremental edits, merge and reload. The merge regression requires each caller to retain its implementation when input IDs collide. A Go-specific incremental edit adds an uninstantiated pointer receiver and checks old and new required paths in both revised graphs. |

GO-F/R may conservatively include every compatible known callable instead of
solving exact value flow. Unknown names/types widen candidates or leave coverage
unresolved. Candidate sets belong to combined analysis. Exact allocation filtering and path feasibility are optional refinements. A base-only snapshot supports structural questions about declarations and overrides.

## Validation

The conformance test compares three sources of evidence.

1. The Go type checker enumerates conformers and method selections. A checked-in
   [fixture manifest](../../../tests/fixtures/runtime_reachability/go/expectations.json)
   pins the expected conformers and terminal bodies for every fixture contract,
   including uninstantiated conformers and contracts the fixture never invokes.
2. The manifest names the invoking body and either its contract or its explicit
   target set. An independent Go AST walk identifies named executable declarations
   and literals in functions and package variable initializers. A literal's label ties the expectation to
   its source file and byte offset without depending on rgctl's generated name.
3. Each natively executed fixture prints the bodies it was designed to witness. The
   harness requires the full declared witness set. The boundary pair keeps
   the program and runtime witnesses fixed while changing the graph input.
   The tagged pair changes both the build and its expected witnesses. The test
   compares the Go build context's selected files to the manifest and passes
   that explicit inventory to graph construction. The two foreign executables
   contribute compiler-checked inventories and explicit source obligations.
   Their runtime witness sets are empty.

The source snapshot and the matching procedural archive supply the actual graph. The oracle never supplies missing edges
or fills missing nodes in that graph. Extra candidates are permitted. The source
boundary and candidate projection are explicit in the report. A failed oracle or
fixture process is an error, not a skipped or successful case.

```sh
# Ordinary tests, including the Go regressions. Requires Rust only.
cargo test --test cli_contracts runtime_reachability_conformance::

# Independent baseline: fails on new obligations beyond its frozen exemptions.
cargo test --test cli_contracts runtime_reachability_conformance::go_candidate_audit -- --ignored --nocapture

# Strict fixture-inclusion gate: all required relationships must be present.
cargo test --test cli_contracts runtime_reachability_conformance::go_strict_candidate_inclusion -- --ignored --nocapture
```

The baseline and strict audits emit a JSON report with `certified: false`, observed runtime
targets, expected structural obligations, and missing endpoints/paths/type facts.
The strict gate requires all required fixture relationships to be present. Passing
it would still establish only fixture conformance: GO-I through GO-P remain
unproved until their universal arguments and implementation evidence are complete.

The small pure contract tests exercise path composition, permitted false positives,
boundary restriction before closure, unresolved in-scope coverage, missing endpoints, and graph-preservation
counterexamples. They validate the helper's exclusion discipline, not extraction
coverage. Additional languages can reuse this helper and supply their own oracles.

## Current fixture results

The frozen suite passes all 140 source identity checks and all 96 required relationships across 29 configurations. Those relationships comprise 57 caller paths, 19 interface-method paths and 20 structural Implements facts. Both compiler-backed audits run when the ignored tests are enabled.

Seven additional executable witnesses exercise indirect and externally supplied arguments, deferred callback invocation, dot-imported reflection, a function-valued package initializer, a signature using a type alias, and one receiver method shared by mutually exclusive type declarations. The build-union test requires the structural edge for each receiver in both individual builds and the combined inventory.

Additional regressions cover a dot-imported alias in the implementation, a returned function that receives a callback, and distinct method bodies in alternative builds.

The builder matches structural method sets after the admitted files have contributed their declarations. An implementation can lead to another contract through an embedded interface. A source method can represent multiple instantiations of its generic receiver. The Go combined view binds actual values to formals, follows return values and reaching definitions, and expands shared arity groups on demand for opaque invocations. These groups exist only in the analysis index. Reflection can supply arguments from a runtime slice. Function iterators can invoke a yield callback supplied by the loop.

The combined query returns **Candidate** for a represented path. It can return **Excluded** when every visited function has a complete local invocation inventory and the target has a matching source body. The implemented inventory rule admits parameterless Go package functions with empty bodies or sequences of bare nullary calls to same-file package functions. This syntax excludes shadowing and other expression evaluations. Requiring the complete reachable closure to satisfy the rule gives L1 for each step of such a query. A missing archive, a stale body identity or an uncovered reachable procedure leaves absence **Unknown**. Structural type conformance alone cannot certify a negative.

The strict audit measures inclusion for these fixtures. Language-wide exclusion still requires the premises in the limits section. In particular, method-set inference for composite generic substitutions, type constraints, package aliases, implicit runtime activations and arbitrary interprocedural value flow needs independent evidence.

The language-scale performance check uses a cold release discover filtered to Go on the Kubernetes `pkg/` and `cmd/` trees. This change records no timing baseline.

## Historical fixture results

Recorded against base revision `f12898cfb21849ac54af2d2999d161a3ae82a198`, using
Rust 1.99.0 and Go 1.27.4. These results concern the stated candidate projection
and these fixtures only; they are not an assessment of every Go construct.

| Fixture | Required relationships | Missing | Observation |
| --- | ---: | ---: | --- |
| Direct call | 1 | 0 | Caller reaches its target. |
| Same-file interface | 9 | 0 | Both caller and contract reach all three methods, including the uninstantiated conformer. |
| Interface and conformer in separate files | 3 | 3 | Missing Implements, the contract path, and the caller path. |
| Promoted method | 4 | 0 | Two conformers select the same promoted source body. |
| Embedded interface | 13 | 4 | All five Implements facts are present. Both Service.Run and its caller lack paths to A.Run and B.Run. |
| Named non-struct receiver | 3 | 3 | Missing Implements, the contract path, and the caller path. |
| Supplied function value | 1 | 1 | Invoke enters Target at runtime. |
| Returned closure in a map | 2 | 2 | Dispatch enters the closure, which calls a captured method value. Both paths are missing. |
| Reflection by literal name | 1 | 1 | Invoke enters SQLStore.Save. |
| Reflection by name parameter | 2 | 2 | ByName enters SQLStore.Load and SQLStore.Save in separate calls. |
| init, go and defer | 3 | 2 | init reaches Boot. Spawn and Later lack paths to their supplied functions. |
| Dependency file omitted | 1 | 1 | The application invokes ReturnedTarget locally. |
| Same dependency file included | 4 | 2 | The direct calls to DependencyInvoke and Supply are present. The two indirect invocations remain missing. |
| Generic type parameter with method constraint | 6 | 0 | Both the generic caller and the constraint method reach value and pointer receiver implementations. |
| Default tag selection | 3 | 0 | The admitted source selects Default.Run. |
| Alternate tag selection | 3 | 0 | The same source directory with the alternate tag selects Alternate.Run. |
| Fields, channels, and closure rebinding | 5 | 5 | Both targets of the rebound capture are required. |
| Instantiated generic receiver and alias | 3 | 3 | Box[string] satisfies Text. Box[int] has an incompatible result type. The shared source body is present. |
| Foreign private method and embedded alias | 5 | 1 | Both caller and contract reach the imported body. The outer Relay conformer lacks its Implements fact. |
| Interface supplied by omitted code | 3 | 1 | The returned typed nil pointer enters its method. Its caller path is missing. |
| Package startup | 5 | 3 | The package-level literal and both init declarations have source identities. Three outgoing paths are missing. |
| Range over a function | 2 | 2 | Both entry to the iterator and the path through yield to Visit are missing. |
| Timer and local callback registry | 2 | 1 | Tick reaches the included dispatcher, whose indirect invocation is missing. |
| Reflected calls and storage | 5 | 5 | Both indexed methods, the variadic callee, the MakeFunc implementation, and the callable read from a reflected field are required. |
| External method name and rejected call | 3 | 3 | The legal unobserved name remains required. The recovered arity panic enters the deferred literal. No path exclusion is asserted for the rejected callee. |
| cgo and pure Go build tags | 2 | 0 | Both native configurations select the expected source and reach their direct targets. |
| OS/architecture-specific factory | 2 | 2 | The Linux/amd64 and Windows/arm64 builds each lack the caller path to their selected callable. |

Across **29 configurations**, all **140 source identity checks** pass. Of **96
required relationships**, **47 are missing**: 38 of 57 caller paths, 5 of 19
contract-to-body paths and 4 of 20 Implements facts. Counts are per fixture
configuration. Multiple checks can expose the same underlying omission.

The strict audit rejects all 47 missing relationships. The [regression
baseline](../../../tests/fixtures/runtime_reachability/go/known_gaps.json)
retains its previous 21 exemptions and fails on the 26 new misses. Seven
[ordinary Go tests](../../../tests/support/go_reachability_obligations.rs)
reproduce missing paths without invoking Go. The incremental interface test
passes for both clean and updated snapshots.

## Limits of this evidence

The two cgo configurations exercise source selection. Native library loading
and foreign function bodies require their own declared boundary. The two
cross-builds exercise explicit file inventories. Neither establishes coverage
for every Go version, build tag combination, or dependency revision.

The oracle inventories the constructs used in these fixtures. Unnamed and
local types, inferred generic instantiations across arbitrary programs,
generated wrappers and implicit activation identities, additional runtime
registrations, and extraction limits still need universal arguments. The
reflection cases pin finite target sets for particular receivers and storage.
A language rule must also cover other in-boundary receivers at the same site.
[Go reflection operations](https://pkg.go.dev/reflect).
[Graph transformation coverage](../runtime-reachability.md#5-conformance-evidence).

These are unproved obligations, not silent exceptions to a certified Go language.
The preservation fixes apply to repository merge and to source-root handling
during graph construction and updates.
