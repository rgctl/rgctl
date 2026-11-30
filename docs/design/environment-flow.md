# Declaration-qualified environment flow

`ParsedSourceFile::environment_facts` indexes source bindings through the already
cached native tree and links separately lowered procedures. Its inputs must be
from the same immutable source revision. The origin query consumes typed facts;
it does not parse source or scan unrelated repositories.

## Records and identity

`EnvironmentBinding` identifies the owning procedure/module UUID and canonical
source declaration span. Reads and stores join by this identity, never by a
repository-wide bare-name match. Lexical scope spans distinguish shadowed
bindings. Parameters are producers; module/package initializers and explicit
assignments supply possible values. Ordinary local reaching definitions stay
authoritative unless a binding crosses a procedure boundary or represents a
separately lowered callable definition value.

`EnvironmentTransfer` connects an exact function-qualified producer and read.
`EnvironmentMemberRead` resolves a bare Java member to its receiver and member
load. `EnvironmentCallable` connects a literal/definition expression to a
canonical separately prepared body. This restores function-value production for
closures without lowering their bodies into their enclosing CFG.

`OriginAnalysis::build_with_environment` combines `OriginInputs` with these
facts and emits `OriginTransferCause::Environment` provenance. Explicit member
loads reuse the existing object-origin/member store. Canonical callable literals
feed the existing callable-value worklist and invocation binder directly through
`build_with_environment`; callers do not need to duplicate them in `OriginInputs`.
The shared candidate budget counts explicit and environment callable inputs.

## Module initialization and imports

`build_module_cfg` reuses the parsed tree to lower one module/package procedure.
It skips declared callable and class bodies, including function literals within
initializers. Those declarations are values, not ordinary execution edges into
their bodies. Module UUIDs are query-local identities supplied by the caller;
module records do not become invented persisted graph functions.

`EnvironmentExport` retains module declarations and their explicit possible
producers. `EnvironmentExternalRead` describes named imports, selected namespace
members or same-package Go reads. `link_environment_modules` resolves against
repository-relative source-module paths. Direct relative JS/TS imports, Python
source-module imports and directory/package-qualified Go state are supported.
Resolved module choices are cached during linking. Unrelated modules with equal
export names do not share bindings.

An unresolved external package, missing export or absent source producer is
coverage evidence. Source-package resolution is deliberately restricted: Go
external module prefixes require a canonical package map; arbitrary import
hooks, wildcard imports, re-exports, namespace-object aliases, import-rebinding
semantics and imported class/function aliases without an exported producer need
further qualification. Existing nominal-symbol candidates may still contribute
conservative warnings; that does not qualify those environment paths.

## Capture and update policy

Captured bindings retain possible writes, including writes after closure
creation and supported Python `nonlocal` updates. Escaped closures keep their
owning binding. This first solver merges invocation/environment instances and
weakly retains alternatives; it does not prove precise closure-instance or
capture-time exclusions. Language constructs outside the tested declaration and
scope forms remain partial. Python class members are not ordinary method lexical
locals; Java implicit instance members use receiver-qualified loads instead.

## Additional operand repairs

Java `field_access` now lowers to member reads/stores. Bare Java member reads can
join the same instance state through `EnvironmentMemberRead`. JS/TS object literal
values use aggregate storage, and callable definitions/literals retain an outer
expression identity while their bodies remain separate. `TypeApplication`
preserves a generic constructor's nominal head without treating type arguments as
that constructor value. These persisted semantics require CFG version 14 and
RBCP v17; previous records invalidate through existing revision guards.

## Bounds, missing facts and consumers

Indexing has syntax-node, declaration and candidate/link limits. Program linking
caps transfers and metadata; the origin solver retains its function, fact,
transfer and work budgets. Missing bindings, producers, receivers or callable
bodies and exhausted budgets remain explicit diagnostics. No process RSS or
repository-scale performance guarantee is inferred from these count bounds.

A function literal lacking a prepared canonical graph callable produces
`MissingCallableDefinition`; the adapter must not invent a target to hide that
extraction gap. Native Java and Go literal bodies now receive canonical extracted identities.
Other unprepared literals still exercise this diagnostic.
Generated constructors, implicit descriptors/`__call__`, decorator replacement,
partial argument prefixes and reflection remain separate models.

These are value-transfer facts usable by shared native dependence consumers.
Consumers can supply them to `OriginAnalysis::build_with_environment` to improve
possible receiver and callable targets. Existing `OriginAnalysis::build` callers
retain their current behavior until they explicitly prepare environment facts. All scalar state dependences are not thereby converted
into caller/callee paths, and interprocedural taint consumption remains separate
work. Empty paths with partial coverage cannot certify upgrade safety.

## Validation

Canonical source fixtures cover all 20 procedural Tier 1 languages: module or
static storage in 19 languages, and native captures in 18 languages. C has no
lexical function literals; Bash uses shell state rather than lexical closures;
Elixir uses lexical captures rather than mutable module globals.

Native regressions also cover captures without fallback,
late writes, nonlocal writes, escaped closures, shadowing, generic constructor
identity, Java members, source-import/package linking, unrelated-module isolation,
module body separation and explicit limits. PHP explicit `use` and Ruby named
method boundaries have negative canonical fixtures. C++ capture defaults/lists
are honored; Java functional-interface activation remains restricted to the
modeled standard invocation names. Direct closure fixtures check the full path from an enclosing formal, through
capture and native invocation, to the enclosing return. Puppet capture tests
establish callback-body identity and lexical flow, without claiming library
dispatch for `map`.

Scope contexts, Java declaration/call owners, static-field type aliases and module
exports are indexed once. Native walks are iterative and explicitly bounded.
Java synthetic initialization and Go literal extraction changes invalidate facts
cache version 17.
