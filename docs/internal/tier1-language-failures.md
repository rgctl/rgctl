# Tier 1 language acceptance failures

This ledger separates original language failures from failures exposed by approved stronger tests. Passing cases establish their asserted behavior; they do not prove every program or language feature correct.

## Current checkpoint

- Original suite: **183 tests; 84 passed, 99 failed**.
- Before test strengthening: **183 tests; 119 passed, 64 failed**.
- After approved test strengthening: **209 tests; 143 passed, 66 failed**.
- After production-only JavaScript/Scala fixes: **209 tests; 145 passed, 64 failed**.
- After approved import-contract test audit: **248 tests; 145 passed, 103 failed**. All 39 new cases expose existing graph/query gaps; no previous passing cases regressed.
- After source-only import fixes: **248 tests; 203 passed, 45 failed**. All 58 import-related failures now pass: the original 18 name-resolution cases, 39 added contracts, and one Elixir arity case previously misfiled under ownership. No passing cases regressed.
- After approved signature/generic test audit: **267 tests; 205 passed, 62 failed**. Added 19 cases (2 pass, 17 fail); all 203 previous passing cases still pass. All 754 production/configuration files stayed unchanged during this test-only phase.
- After source-only signature/generic fixes: **267 tests; 234 passed, 33 failed**. All 28 signature/generic failures and one Elixir capture case now pass; all 205 previous passing cases remain green.
- After approved inheritance test audit: **292 language tests; 239 passed, 53 failed**, plus 8 shared contracts (2 pass, 6 fail). Strengthened 12 original cases and added 25 language cases and 8 shared contracts; all 691 production/configuration fingerprints stayed unchanged.
- After authoritative resolver and dedicated language source fixes: **292 language tests; 272 passed, 20 failed**, plus **8/8 shared contracts passing**. All 32 inheritance/receiver failures (12 original, 20 newly exposed) and one PHP nullable-call case now pass. All 239 previous passing cases remain green.
- After the Rust parent-import follow-up: **305 language tests; 285 passed, 20 failed**, plus **8/8 shared override contracts passing**. All 13 new Rust contracts pass, and the original broader Rust import regression is fixed. The remaining 20 failure names exactly match the previous checkpoint.
- Group1 execution test audit: **338 tests; 289 passed, 49 failed**. Added33 contracts:4 passed/29 failed; all715 production/configuration fingerprints unchanged.
- After group1 source fixes: **338 tests; 323 passed, 15 failed**. All33 new contracts and5 original failures pass; no prior passing case regressed.
- After approved Java inventory/selector corrections: broader callable suite **26 passed /1 failed**. Both Java failures are resolved; the override loop now exposes a TypeScript overload-override failure.
- C++ lambda identity / TypeScript override test audit: **364 tests; 330 passed, 34 failed**. Added26 contracts (7 pass/19 fail); all323 previously passing cases remain green. All717 production/configuration fingerprints stayed unchanged. Tests are reviewed and frozen before source implementation.
- After C++ lambda identity / TypeScript override source fixes: **364 tests; 349 passed, 15 failed**. All26 new contracts pass; the remaining15 failure names are unchanged. Broader callable identity is **27/27**, and shared override contracts remain **8/8**.
- After source-only reference/call-resolution fixes across SQL, Markdown, Dart, Lua, Puppet and Swift: **364 tests; 358 passed, 6 failed**. All9 targeted failures pass; no prior passing case regressed. All1133 frozen files and290 embedded sections remain unchanged.
- After authorized Groovy grammar/semantic fixes and one exact approved coverage-fixture append: **364 tests; 361 passed, 3 failed**. All3 Groovy failures pass; other assertions remain frozen. Expanded tracking covers1169 files and290 embedded sections.
- After remaining Kotlin/Puppet/SQL grammar fixes and the discussed ERB test-stage correction: **364 tests; 364 passed, 0 failed**. All frozen-suite failures are resolved; broader externally observed limitations are tracked separately.
- The earlier strengthening phase added **26 tests: initially 25 passed, 1 failed**; its two exposed defects were subsequently fixed in production.
- At the import checkpoint, of the 64 original pending failures before the import work, **19 are now fixed and 45 remain**. None of the original 84 passing tests regressed.
- During the earlier source-fix phase, all 1,124 then-frozen test/fixture files stayed unchanged. The earlier import test-only audit changed only authorized tests: all 752 production/configuration files and 290 embedded test sections stayed unchanged. The resulting 1,125 test/fixture files are now frozen.

## Newly exposed failures resolved

- [javascript::same_file_private_methods_keep_their_class_owner_and_public_name_separate](../../tests/tier1_language_acceptance/javascript.rs#L379) — Class-dependent identity checks pass; Left.runLeft has no Calls edge to Left.#finish when private/public and same-file class competitors are present.
- [scala::companion_object_and_class_methods_keep_distinct_identity_and_dispatch](../../tests/tier1_language_acceptance/scala.rs#L387) — Distinct class/object nodes exist, but their methods lack the expected non-file Contains owner.

Both cases now pass after production-only fixes: JavaScript supplies a private target from a proven class owner; Scala emits exact owner-to-callable relations. Both language semantics versions are now 3 to invalidate stale cached facts. These defects were newly exposed by test coverage. An initially over-prescriptive JS QName equality assertion was corrected against the established File-vs-Native naming policy; that formatting difference is not counted as a production defect.

## Import source checkpoint

The source-only import batch is complete. Language adapters emit typed binding facts and syntax-proven usage. Shared indexed resolution preserves caller Uses-to-import links, resolves available declarations without same-name guessing, follows re-export chains with cycle detection, and makes local/original names searchable in native, copied and in-memory graph indexes. Unused bindings also link to known declarations. Actual declaration IDs remain unchanged.

Related HCL traversals now resolve within their module directory; Puppet class edges use typed endpoints with source-owner evidence; PHP fallback selects the exact namespace/global function; TypeScript namespace calls retain their written receiver. Elixir explicit only-list entries use source arity, independent of same-named local functions with other arities. A narrow Python straight-line import overwrite case is also corrected.

All 1,125 frozen test files and 290 embedded test sections remain unchanged. Facts cache format is 21 and callable-resolution semantics version is 23. Machine evidence: .rgctl/coverage-review/import-source-fix-results.json.

Categories were corrected for two previously misfiled cases: the fixed Elixir import-arity case is now imports/name resolution; remaining PHP self/parent calls are receiver dispatch. The largest remaining groups are extraction/execution (15), receiver dispatch (12), and signatures/generics (11).

## Signature/generic test checkpoint

The original 11 cases now have source-site provenance, exact declaration/edge inventories and genuine decoys. Added controls cover generic forwarding, declared type parameters versus a concrete class T, caller type parameters shadowing that class, named arguments in nonalphabetic declaration order, varargs versus ordinary arrays, Go indexed function values, unresolved receivers and Dart nested/unavailable heritage.

All new test source remains grammar-valid; C#, Java, Groovy, Go and Swift compiler controls passed where available. Production stayed unchanged across all 754 fingerprints; original 290 embedded test sections are untouched. Tests are now frozen in .rgctl/coverage-review/signature-acceptance-test-freeze.json before source implementation.

## Signature/generic source checkpoint

Typed declaration and call evidence now remains separate from stable declaration identity. Language-selected semantics handle declared type parameters, explicit/inferred type arguments, source-order/named arguments, genuine variadic declarations and explicit SQL casts. Graph selection uses established lexical, receiver or import families; exact lexical callable provenance preserves sibling local functions without trusting speculative type-based identities.

Go and Kotlin recover grammar-specific generic invocation shapes using syntax and scope evidence. Swift retains return-context inference and known source owners. Dart emits only outer direct heritage types, preserving unavailable prefixed parent facts without local decoy capture. Elixir counts pipeline inputs and distinguishes capture creation from invocation.

All 28 signature/generic failures are resolved. The additional Elixir capture fix was checked with local and remote zero-arity capture creation, a genuine remote call, and invocation of a captured function. Tests stayed frozen: 1,125 file hashes and 290 embedded sections match. Facts cache format and callable-resolution semantics version are both 24.

Mandatory quick preflight, strict acceptance-target lint, 1,002 shared unit tests, 117 owned language unit/depth tests, 15 identity/determinism/metamorphic/snapshot/stable-key checks and 2 identity storage checks pass. There are 6 existing unit-test ignores across those unit suites. Java/Groovy and C#/Kotlin native/legacy parity controls pass. Nine outside-repository shared controls verify qualified nominal types, distinct SQL types and Java array applicability.

At this historical checkpoint, the broader callable-identity suite reported 24 passing and 3 failing tests outside the acceptance inventory (see the Rust follow-up below for current results). Two frozen Java assertions count/select synthetic initializer functions incorrectly; a Rust single-file `use super::helper` case lacks its intended Calls edge. These need separate review; no test was changed. The broader suite was not part of the earlier 15-check subset, and no separate pre-phase checkout rerun was performed. Strict all-target language lint also encounters a preexisting Java embedded-test `manual_contains` warning; production lint passes.

Machine evidence: .rgctl/coverage-review/signature-source-fix-results.json.

## Authoritative override resolver source checkpoint

One UUID-based resolver in rgctl-graph/src/override_resolution.rs now owns hierarchy linearization, method lookup and nearest override construction. Extraction feeds typed source facts into it without materializing a backend. The analysis MRO API retains compatibility wrappers that delegate the same resolver; the duplicate linearizers and override algorithms were removed. No additional analysis/CFG override pass is invoked in production.

Source adapters in each language's semantics/dispatch modules supply exact owners, hierarchy policy, override eligibility and explicit parent/trait intent. A hiding member can implement an interface without overriding its class parent. Go embedding is promotion rather than overriding; complete method signatures govern conformance. Calls retain the resolved interface/base declaration when concrete runtime identity is unknown, and explicit parent/trait calls are never redirected to child implementations.

Each of the eight language source tasks had its own dedicated agent. Final owned acceptance: C# **19/19**, Go **20/20**, PHP **13/13**, Dart **16/17**, Groovy **12/16**, Rust **9/9**, Scala **13/13** and Swift **13/14**. Their remaining failures are outside this category. PHP nullable receiver dispatch also improved through the same binding evidence.

All 1,126 frozen files and 290 embedded sections match. Two narrowly scoped shared-test corrections were explicitly approved by the user after freezing: isolate the original super.work() invocation from existing implicit Java class-initialization calls, then select original native calls by SourceLocation rather than an optional identifier-byte field. No expected override or call target changed; no other frozen tests changed. Both exception hashes and approvals are recorded in the freeze manifest.

Final mandatory quick preflight and strict frozen-test-target lint pass. Shared suites: **1,002 passed**, with 5 existing ignores. Supporting Java unit/depth checks: **55 passed**. Dedicated language unit/depth checks: **99 passed**, with 1 preexisting coverage-fixture failure and 1 existing ignore. All **17** identity/storage/determinism/metamorphic/snapshot/stable-key checks pass. Facts cache and callable-resolution versions are **25**.

Separately tracked at this checkpoint: the broader callable-identity suite was **24 passing / 3 failing** (now **25 / 2** after the Rust follow-up); the Go depth coverage-fixture gap recorded here was subsequently resolved by the approved follow-up below; frozen Java test all-target lint retains its preexisting manual_contains warning. None was hidden by weakening a test or fabricating a coverage hit. Cold spill output uses the already resolved authoritative edges; opt-in legacy recomputation depends on available policy facts.

Evidence: .rgctl/coverage-review/inheritance-source-fix-results.json and the per-language source-result artifacts.

## Go coverage fixture follow-up

The user-approved correction adds one real function literal to the Go coverage corpus while preserving every original corpus entry and assertion. It also checks the anonymous declaration span, canonical owner, parameter/return types, actual inner call ownership and absence of eager invocation during creation.

All **59 active AST kinds** are now exercised. All **14 Go unit tests, 2 depth tests and 20 Go graph acceptance tests pass**; strict Go test-target Clippy and mandatory quick preflight pass. The exact added fixture compiles and executes with the installed Go compiler. A separate graph control verifies one literal-to-target Calls edge and no eager factory call.

The original fixture still fails precisely on func_literal zero hits in a fresh process using the same production dependencies. No handler or manifest was disabled, and all **696 production/configuration hashes are unchanged**. The prior coverage-fixture failure is resolved; the 20 unrelated language acceptance failures are unchanged. The approved crate integration test is now explicitly included in the expanded **1,127-file** freeze manifest.

Evidence: .rgctl/coverage-review/go-function-literal-fixture-results.json.

## Rust parent-import follow-up

The dedicated Rust agent added 13 contracts before source changes. All 13 initially failed; the existing 9 Rust acceptance tests passed and all 696 checked production/configuration fingerprints stayed unchanged. The tests were reviewed and frozen before implementation. One later exact-file declaration selector correction was explicitly approved: suffix selection also matched the intentional separate-crate decoy. All fixtures and exact graph expectations were retained, and the corrected file was refrozen.

Rust now records typed out-of-line module provenance, preserves parent traversal, and resolves within proven source files using exact declaration names. The ownership index preserves ambiguity between library/binary roots and rejects qualified-name suffix decoys. Imported function calls no longer manufacture constructor edges or alias-named external classes; real tuple-struct and enum construction targets the source type. Same-file import targets are rebased on cached-facts replay. Declaration names and identity rules are preserved. Rust semantics version is **5**; facts cache format is **26**.

Verification: **22/22 Rust acceptance**, **29/29 Rust unit/depth**, **98/98 shared extraction**, and **8/8 shared override contracts** pass. The unchanged original Rust callable regression passes; the broader callable suite is now **25 passed / 2 failed**, with the same two Java inventory/selection assumptions remaining. The complete language suite is **285 passed / 20 failed**; its failure names exactly match the previous ledger. Strict library lint and mandatory quick preflight pass.

All **1,128 frozen files and 290 embedded test sections** match after the approved selector exception. Eleven external controls cover physical module ownership, separate crates, attributes, raw identifiers, exact-name decoys, native/legacy parity, and reversed file order. Additional controls verify actual cache hits, stable declaration IDs under line shifts/parameter renames/body edits, and isolated callable hash changes.

Cargo/crate-instance identity, redirected/attributed or raw module declarations, and unproven nonstandard roots remain conservative. Existing unrelated unimported factory heuristics remain outside this change. No cold corpus benchmark was run.

Evidence: .rgctl/coverage-review/rust-super-import-source-results.json, .rgctl/coverage-review/rust-super-import-source.diff, and .rgctl/coverage-review/rust-super-import-final-verification.json.

## Group1 execution source checkpoint

Dedicated C++, ERB and Groovy agents strengthened tests first, stopped for root review/freeze, then changed source only. The33 new compiler-checked contracts initially had4 passes and29 failures. All715 production/configuration fingerprints were unchanged during the test phase; all prior test fixture/assertion text was retained. The frozen scope was1131 files and290 embedded sections.

C++ propagates bounded evaluation context and actual callable ownership, suppresses unevaluated Calls/Instantiates, and distinguishes capture initialization from lambda body execution. ERB uses one byte-preserving Ruby CST projection/index per template, retaining real reads/interpolation and exact block ownership. Groovy parses one execution overlay for interpolation, retains original ordinary-call typing, preserves one canonical closure, and supplies correct parameter binding/String/implementation evidence. Supported split APIs share the authoritative language implementation.

All33 new contracts and5 original failures now pass: **323 passed /15 failed /338 total**, with no passing-case regressions. Owned acceptance: **C++24/24, ERB18/19, Groovy23/26**; the4 remaining owned failures are the unchanged ERB dedup case and3 Groovy grammar blockers. All35 owned unit/depth tests, strict language library lint,8 shared override contracts, and mandatory quick preflight pass. Acceptance-target lint passes with a documented command-line exception for the preexisting frozen Rust helper too_many_arguments warning; no test was edited to silence lint. Source hashes stayed unchanged during combined verification.

C++ semantics is4, ERB2, Groovy5; facts cache format remains26. No cold corpus benchmark was run. External compiler/runtime, source ownership, lossless capture, cached-facts replay and scoped identity/hash controls are recorded in the per-language reports. These are finite contracts, not complete language proofs.

Evidence: .rgctl/coverage-review/execution-group1-source-fix-results.json and execution-cpp/erb/groovy-source-results.json/source.diff.

## Approved Java test corrections and newly exposed findings

The two previously approved corrections in tests/tier1_callable_identity.rs are now applied: count5 Java callables including real synthetic initializers, and select the unique intended Child quote/Quote source method before checking its exact Base signature and Overrides target. Every UUID/hash/body-isolation/layout/parameter-rename/snapshot and exact override assertion remains. Both Java failures pass; all-tier1 callable identity/hash/snapshot validation now completes successfully. Mandatory quick preflight passes again after these approved test corrections; production hashes remain unchanged.

The broader suite is **26 passed /1 failed**. Its override loop now reaches TypeScript: Child.quote(number|string) has no extraction-time Overrides edge, while the existing assertion requires one matching Base method. The fixture also contains Base number/string overload signatures. This newly exposed overload/override behavior needs investigation; the assertion was retained. The loop stops at TypeScript, so later iterations are not established by that run.

A separate external control confirms a preexisting **C++ lambda identity defect**: adding blank lines changes the generated QName and UUID, and two same-line native lambda declarations collapse into one graph function. The line-based generator is byte-identical to the pre-source baseline. This is tracked outside the15 acceptance failures for a dedicated test-first identity correction.

Evidence: .rgctl/coverage-review/java-callable-approved-test-corrections.json and .rgctl/coverage-review/execution-cpp-lambda-identity-known-gap.json.

## C++ lambda identity and TypeScript override test checkpoint

Dedicated C++ and TypeScript agents added26 contracts before production changes. C++ covers distinct same-line/nested lambdas, canonical overloaded owners, layout and parameter-name stability, containing-source hash behavior, unknown callback rejection, separate translation units, real facts-cache replay and snapshots. TypeScript covers nearest implementation overrides, independent overload declarations, static/instance identity, private/constructor exclusions, abstract/interface contracts, exact owner decoys, compiler-selected Calls and stable instance identity.

All15 C++ fixture variants compile as strict C++20. TypeScript compiler controls validate15 valid groups and3 expected-invalid diagnostics, and compiler API checks establish the exact overload declaration selected by Calls. The user selected compiler-selected exposed overload declarations for TypeScript Calls; Overrides retain nearest runtime implementations, with signature contracts when no implementation exists. No speculative child implementation Calls are permitted.

The test-only checkpoint is **330 passed /34 failed /364 total**: the original15 failures plus19 exposed by the26 new contracts. All717 production/configuration hashes and290 embedded test sections were unchanged during strengthening. The resulting1133 test/fixture files are frozen in .rgctl/coverage-review/identity-overrides-acceptance-test-freeze.json. Source implementation is now authorized, without test edits.

Evidence: .rgctl/coverage-review/identity-cpp-test-results.json and identity-typescript-test-results.json.

## C++ lambda identity and TypeScript override source checkpoint

C++ now identifies anonymous lambdas by deterministic owner-local ordinals and canonical enclosing callable/overload identity, including nested lambdas. Layout, parameter spelling and body hashes do not enter the generated identity. Actual capture/body ownership is retained; separate files and same-line lambdas stay distinct. Existing named declaration identities are preserved.

TypeScript now supplies ordinary instance/static method slots to the existing authoritative override resolver. Static signatures and bodies have separate identities while existing instance IDs remain stable. Exact source-owner and local heritage evidence survives repository/facts-cache qualification. Calls select the proven exposed overload declaration independently from runtime Overrides; abstract/interface signatures remain contracts when no body exists. Private methods, private brands, constructors and accessors stay outside runtime override participation. Native/split extraction and cached replay preserve the reviewed contracts.

The final full run is **349 passed /15 failed /364 total**, with exactly the previous15 failure names. All26 added contracts pass, including19 that failed before source implementation. C++ acceptance is **34/34**, TypeScript **27/27**; broader callable identity is **27/27** and shared override contracts **8/8**. Shared helper/extraction/graph/analysis units report **982 passed**, with5 existing ignores. Owned C++/TypeScript unit/depth tests report **35 passed**; strict owned library lint passes. Mandatory quick preflight passes. Acceptance-target lint passes with the previously documented command-line exception for the frozen Rust helper; tests were not edited to silence it.

All1133 frozen test/fixture files and290 embedded test sections match. C++ and TypeScript semantics are5; global extraction semantics is26 and facts format remains26. Four real saved graphs captured under global semantics25 rebuild to26 without source edits: C++ function inventory4→5, TypeScript4→6, partial-file C++8→10 and partial-file TypeScript8→12. The partial-file controls also rebuild the unchanged second file, repairing previously collapsed identities.

TypeScript direct per-file receiver contracts are covered. Inherited-only/imported/external exposed-member selection, new-expression receivers and full generic/union inference remain conservative unless an earlier exact policy proved the target. Extending these needs separate frozen contracts and a shared exposed-member API; current tests do not prove every TypeScript feature. No cold corpus benchmark was run and no performance claim is made.

Evidence: .rgctl/coverage-review/identity-overrides-source-fix-results.json, identity-overrides-source-fix.diff, identity-typescript-source-results.json and identity-legacy-snapshot-rebuild-results.json. User-requested `cargo +1.100.0 clean` completed after all agent builds; the target directory is absent. Verification logs and reports are preserved outside Cargo artifacts. No builds were run after cleanup.

## Reference and call-resolution source checkpoint

Dedicated SQL, Markdown, Dart, Lua, Puppet and Swift agents changed production only under the existing freeze. All9 targeted failures now pass. SQL distinguishes relation names from actual invocations and canonicalizes quoted/unquoted identifier components while retaining raw token spans. Markdown retains the first normalized definition and applies full Unicode case folding without decoding raw label escapes/entities or conflating non-ASCII spaces. Dart carries the original typed receiver through cascade sections. Lua selects proven local-table slots independently of colon/dot sugar and rejects mutation/alias/shadow uncertainty. Puppet canonicalizes proven resource type/title references while keeping dynamic declarations distinct from literal catalog entries. Swift connects actual deferred execution to the existing closure and retains ordinary callback uncertainty.

Markdown external controls exposed path-dependent facts being reused across files. A typed language-owned `path_sensitive_facts` policy now scopes Markdown cache keys to physical source paths. Warm same-file hits persist; duplicate-content files, relocated repositories and relative targets at different depths stay independent. Other languages retain their prior content-only keys. No serialized layout changed. The only dependency change adds an already-locked unicase2.9 package reference to Markdown.

Final verification: **358 passed /6 failed /364 total**; remaining names are exactly the previous15 minus the9 targeted failures. Owned acceptance is SQL10/10, Markdown9/9, Dart17/17, Lua9/9, Puppet8/9 and Swift14/14; Puppet's numeric-expression grammar failure is unchanged. All83 owned unit/fixture/depth tests,1002 shared units (5 existing ignores),27 broader callable tests and8 shared override contracts pass. Strict owned library lint and serial mandatory quick preflight pass. Acceptance-target lint retains only the documented command-line exception for the frozen Rust helper.

All1133 test/fixture files and290 embedded sections match; no tests were added or changed. Global extraction semantics is27; facts format remains26. Language semantics: SQL4, Markdown3, Dart6, Lua3, Puppet3, Swift5. Native/split parity is established where supported; Swift and Lua split APIs now delegate to their authoritative extract_all implementations.

External controls also record two additional open grammar gaps: valid doubled-quote SQL invocation identifiers and namespaced Puppet resource references. They are outside the current frozen failure count. Typed SQL table/CTE References and broader language receiver/alias/inference cases remain documented follow-ups. Compiler/runtime checks were used where available; Dart, Lua and Puppet lack installed runtimes, and no PostgreSQL server was available. No cold corpus benchmark or universal language-correctness claim is made.

Evidence: .rgctl/coverage-review/reference-source-fix-results.json, reference-source-review.json, reference-source-fix.diff and per-language reference-*-source-results.json reports.

## Groovy grammar source checkpoint and remaining plans

Dedicated agents researched Groovy, Kotlin, Puppet, SQL and ERB before implementation. The user authorized only Groovy source changes, then explicitly approved one five-line trait/method-pointer addition to the existing Groovy coverage corpus. Root reviewed that exact append; no original fixture text or assertions changed. The file is refrozen. Tracking now additionally includes36 previously unlisted crate-local test/fixture files, for1169 files plus290 embedded sections; the other newly tracked files match HEAD.

Groovy now uses an audited production-only vendor patch of tree-sitter-groovy0.1.2 at immutable upstream revision, composed with Java0.23.4 and generated using Tree-sitter0.24.4/ABI14. All159 original named kinds and existing fields remain; only trait_declaration and method_pointer_expression are added. A boundary-only scanner accepts omitted final statement separators before closing brace/EOF. Trait nodes use typed mixin facts and the existing authoritative RightmostMixins resolver. Pointer creation emits no target Calls; real calls inside receiver expressions remain. Canonical GString closure identity/hash and parameter visibility are preserved.

Final verification: **361 passed /3 failed /364 total**, Groovy26/26, owned unit/depth/coverage7/7, shared units1002 (5 existing ignores), broader callable27/27 and shared override8/8. Strict owned library lint, documented acceptance-target lint and mandatory serial quick preflight pass.22 compiler/parser controls agree; Groovy4.0.22/5.0.2 runtime controls, native/split/cache/snapshot/lossless/identity/hash and legacy-MRO parity pass. Global extraction semantics is28, Groovy6, facts format26; serialized layout is unchanged. No cold corpus benchmark or universal correctness claim is made.

Remaining frozen failures are Kotlin's same-line member terminator, Puppet's numeric final expression and ERB's edge multiplicity assertion. Kotlin's isolated scanner patch passes14 unchanged tests; Puppet's focused grammar prototype parses both its numeric and external namespaced-reference gaps, with adapter work still planned. SQL's lexer prototype fixes external doubled-quote identifiers and preserves all kind/field IDs; its10 unchanged tests pass. These other language changes remain plans. ERB production snapshots/CLI already contain2 canonical edges, one per block; its raw facts/builder/MemoryBackend retain3 reads. The preferred ERB correction is an explicitly approved one-test snapshot-stage assertion, preserving raw evidence; it is not yet authorized or applied.

Evidence: .rgctl/coverage-review/grammar-groovy-final-verification.json, grammar-groovy-source-results.json, grammar-groovy-approved-test-exception.json and grammar-research-summary.json. Individual grammar-*-research-plan.json reports retain upstream links, candidate diffs, alternatives and open decisions.

## Remaining grammar source checkpoint: frozen suite green

The user instructed implementation of the discussed remaining fixes, including the specifically described ERB test-stage correction. Kotlin now vendors the validated two-line closing-brace scanner fix, retaining its parser/schema/ABI14 bytes. SQL vendors the escaped-quote lexer fix: one generated C lexer line changes while all729 kind IDs,53 fields and node-types bytes remain. Puppet vendors the focused final-block-expression/qualified-reference-head grammar, retaining its62 named kinds, plus source-proven namespaced type-role decoding and alias/dynamic/Class boundaries. Minimal production-only packages include immutable upstream/license/generator provenance and no imported tests. Root coordinates the three Cargo patches and lock replacements.

Only the discussed ERB test changes in this batch. Its identical source fixture and original raw target inventory/all exact assertions remain. New native evidence requires3reads, split2+1 across blocks; the existing edge multiplicity assertions now run against actual production snapshot topology. No ERB producer/global fixture-helper/Calls coalescing changed. The exact before/after diff is recorded and refrozen. All1169 files and290 embedded sections match the authoritative remaining-grammar-test-freeze manifest; no unapproved test changes or new test cases occurred.

Final serial verification is **364 passed /0 failed /364 total**. Kotlin14/14, Puppet9/9, SQL10/10 and ERB19/19 acceptance pass. All19 owned unit/depth/visibility tests,1002 shared units (5 existing ignores),27 broader callable tests and8 shared override contracts pass. Strict owned library lint, documented acceptance-target lint and mandatory preflight pass. Global extraction semantics is29; Kotlin/Puppet/SQL rules are4/4/5, ERB remains2, and facts format26 is unchanged.

The two previously tracked external SQL escaped-identifier and Puppet namespaced-reference gaps are resolved. Finite tests do not prove universal language correctness. External probes separately record Kotlin same-simple-name cross-package receiver ambiguity, separate sibling-terminator/legacy relation-parity limits, and Puppet qualified expression type parameters such as Optional[Profile::Alias]. Broader inference/catalog/dialect limits remain in per-language reports. No cold corpus benchmark or performance claim is made.

Evidence: .rgctl/coverage-review/remaining-grammar-final-verification.json, remaining-erb-approved-test-correction.json, grammar-kotlin/puppet/sql-source-results.json, and grammar-research-summary.json.

## Verification

- Historical import source checkpoint: mandatory quick preflight and strict acceptance-target Clippy passed; **347 shared tests passed** (4 existing ignored), and **all 15 identity/determinism/metamorphic/snapshot checks passed**. Owned language crate suites and strict Clippy also passed. Full acceptance: **203 passed / 45 failed / 248 total**.

- Import test-only checkpoint: mandatory quick preflight and strict acceptance-target Clippy passed. All 752 production/configuration files and 290 embedded test sections remain unchanged. Added coverage includes missing declarations, actual binding Uses edges, real find queries by alias/original, exact declaration targets, decoy rejection, applicable shadowing/file scope, grouped imports, filtered prefixes, re-export chains and cycles.

- Earlier production-fix checkpoint (historical): mandatory quick preflight passed; all 15 identity/determinism/metamorphic/snapshot checks passed. The complete acceptance suite is 145 passed / 64 failed. All 1,124 frozen test/fixture hashes and 290 embedded test sections are unchanged.

- Mandatory quick preflight passed after strengthening (formatting, strict workspace lint, all workspace test-target compilation).
- Strict Clippy for tier1_language_acceptance passed.
- Sensitivity verification: 12 call/identity/owner controls and 7 structural controls pass; all 14 applied bad-output mutation modes are now rejected by the stronger tests.
- Eight durable registry-selected semantics tests pass, covering Lua, JavaScript, TypeScript and Rust environment bindings/capture behavior. The invalid Rust outer-capture case is explicitly a diagnostic/rejection test; valid module and closure controls are separate.
- Compiler controls passed where installed for C, C#, Java, Swift, Python and TypeScript; Dart received pinned-grammar validation only.
- Earlier test-strengthening fingerprint (historical): **624 production files checked, 0 changed**.
- Earlier production checkpoint: 1,288 unit tests and 15 identity/determinism/metamorphic checks passed. These are historical results, not claimed fresh executions for this test-only phase.
- Cold corpus benchmarks were not run; no performance claim.

## Run history

| Run | Total tests | Passed | Failed |
| --- | ---: | ---: | ---: |
| 1 | 183 | 84 | 99 |
| 2 | 183 | 88 | 95 |
| 3 | 183 | 98 | 85 |
| 4 | 183 | 103 | 80 |
| 5 | 183 | 115 | 68 |
| 6 | 183 | 119 | 64 |
| 7 | 209 | 143 | 66 |
| 8 | 209 | 145 | 64 |
| 9 | 248 | 145 | 103 |
| 10 | 248 | 203 | 45 |
| 11 | 267 | 205 | 62 |
| 12 | 267 | 234 | 33 |
| 13 | 292 | 239 | 53 |
| 14 | 292 | 258 | 34 |
| 15 | 292 | 272 | 20 |
| 16 | 305 | 285 | 20 |
| 17 | 338 | 289 | 49 |
| 18 | 338 | 323 | 15 |
| 19 | 364 | 330 | 34 |
| 20 | 364 | 349 | 15 |
| 21 | 364 | 358 | 6 |
| 22 | 364 | 361 | 3 |
| 23 | 364 | 364 | 0 |

## Remaining failure categories

Categories remain provisional triage, not proven shared root causes.

| Category | Failed |
| --- | ---: |
| None in the frozen acceptance suite | 0 |

## By language

| Language | Passed | Failed | Original baseline failed |
| --- | ---: | ---: | ---: |
| bash | 8 | 0 | 0 |
| c | 8 | 0 | 3 |
| cpp | 34 | 0 | 3 |
| csharp | 19 | 0 | 6 |
| dart | 17 | 0 | 5 |
| elixir | 11 | 0 | 4 |
| erb | 19 | 0 | 4 |
| go | 20 | 0 | 5 |
| groovy | 26 | 0 | 8 |
| hcl | 10 | 0 | 4 |
| java | 13 | 0 | 3 |
| javascript | 14 | 0 | 4 |
| kotlin | 14 | 0 | 8 |
| lua | 9 | 0 | 5 |
| markdown | 9 | 0 | 3 |
| Selected-semantics analysis | 8 | 0 | 0 |
| php | 13 | 0 | 5 |
| puppet | 9 | 0 | 5 |
| python | 10 | 0 | 2 |
| ruby | 6 | 0 | 2 |
| rust | 22 | 0 | 3 |
| scala | 13 | 0 | 5 |
| sql | 10 | 0 | 5 |
| swift | 14 | 0 | 4 |
| typescript | 27 | 0 | 3 |

The inventory guard is one additional passing test; it still verifies exactly 24 Tier 1 languages.

## Known coverage limits

- Calls retain resolved source declarations; concrete runtime implementation expansion requires receiver-flow proof and is not performed by override construction.
- Go nominal declaration Implements aggregates T/*T implementation capability; it alone is not a proof of value assignability. Method-expression receiver eligibility is checked separately.
- Cross-file type views/imported aliases, broad generic constraints, parameterized trait paths, variance and interprocedural receiver flow remain conservative outside the focused controls.
- Dart local-function QName ownership can remain ambiguous; its new binding guard keeps the call indirect rather than falsely capturing a class member.
- New cold dispatch properties are skipped during spill; the production resolver consumes typed hot facts and persists resolved edges. The opt-in legacy MemoryBackend adapter requires the corresponding policy facts for equivalent recomputation and is not a second production pass.
- Scala, Dart and PHP compilers are unavailable; pinned grammar validation and source-fact controls were used. Scala split legacy extraction APIs remain unsupported; Swift and Lua now delegate to authoritative extraction with verified parity.
- No cold corpus performance or memory benchmark was run.

- Full constraints, variance, generic type-system inference, broader defaults/variadics and type-parameter alpha-renaming identity are outside these focused contracts.
- Java applicability and the frozen inherited-overload specificity contract pass; broader overload/type-inference combinations remain outside those finite contracts.
- Java isolated-file implicit java.lang normalization cannot exclude a same-package nominal declaration in another unavailable file; compiler/classpath context remains needed.
- Durable capture tests lack the remote zero-arity negative control. Local/remote zero-arity creation, real calls and invoked captures were verified outside the repository.
- Distinct SQL varchar/text types, quoted type spellings, qualified nominal pkg.T versus generic T, and Java primitive-array non-boxing were verified by outside-repository review controls; adding durable tests requires user approval.
- Kotlin, Elixir and Dart compiler controls remain unavailable; SQL backend unavailable. Their pinned grammars were validated in the test-only phase.
- No cold corpus benchmark was run; no throughput or memory claim.

- Finite fixtures establish the asserted contracts, not complete language correctness.
- Missing typed imports retain caller Uses and searchable bindings; they are not sent to legacy heuristic cross-repository call merge. Authoritative cross-repository import resolution remains follow-up work.
- ECMAScript bare package specifiers are not guessed from same-named repository files; package exports/tsconfig/runtime package mapping need explicit resolver context.
- C++ quoted include reachability is modeled; compiler-configured angle include search paths remain unresolved.
- Python overwrite handling proves only a straight-line prefix in the same function. Control-flow, nested late binding and environment-changing barriers stay conservative.
- Elixir explicit keyword only-lists and arities are covered; import-all/except/dynamic lists and default-argument-generated arities remain outside this fix.
- Wildcard/type-only/default/CommonJS/dynamic import forms and broader type/module alias shadowing are not proven by this acceptance batch.
- Direct binding-to-declaration Uses links, extra ambiguity/header/overload controls and local-import overwrite behavior were checked through temporary diagnostics, not newly added durable tests; tests stayed frozen.
- No cold corpus benchmarks were run; no throughput or memory-regression claim.

## Remaining failing cases

### dart

- [dart::nullable_cascade_sections_retain_the_original_typed_receiver](../../tests/tier1_language_acceptance/dart.rs#L236) — Extraction and execution semantics.

### erb

- [erb::repeated_fact_reads_share_one_target_and_one_edge_per_block](../../tests/tier1_language_acceptance/erb.rs#L149) — Fixture assertion stage (deduplication).

### groovy

- [groovy::last_implemented_trait_wins_same_signature_method_conflicts](../../tests/tier1_language_acceptance/groovy.rs#L371) — Grammar support.
- [groovy::semicolon_free_inline_method_bodies_keep_their_calls](../../tests/tier1_language_acceptance/groovy.rs#L394) — Grammar support.
- [groovy::taking_a_method_pointer_does_not_execute_the_referenced_method](../../tests/tier1_language_acceptance/groovy.rs#L333) — Grammar support.

### kotlin

- [kotlin::same_line_class_member_terminators_do_not_lose_declarations_or_calls](../../tests/tier1_language_acceptance/kotlin.rs#L655) — Grammar support.

### lua

- [lua::colon_and_dot_call_sugar_select_the_same_table_method_without_sibling_capture](../../tests/tier1_language_acceptance/lua.rs#L126) — Extraction and execution semantics.

### markdown

- [markdown::first_matching_reference_definition_wins_over_later_duplicate_definitions](../../tests/tier1_language_acceptance/markdown.rs#L215) — Extraction and execution semantics.
- [markdown::reference_label_matching_uses_unicode_case_folding](../../tests/tier1_language_acceptance/markdown.rs#L238) — Extraction and execution semantics.

### puppet

- [puppet::numeric_final_expression_in_a_function_body_is_valid_puppet](../../tests/tier1_language_acceptance/puppet.rs#L428) — Grammar support.
- [puppet::resource_references_resolve_type_case_and_quoted_titles_without_sibling_capture](../../tests/tier1_language_acceptance/puppet.rs#L303) — Extraction and execution semantics.

### sql

- [sql::cte_relation_shadows_table_name_without_calling_a_same_named_function](../../tests/tier1_language_acceptance/sql.rs#L165) — Lexical bindings.
- [sql::from_relation_names_are_not_function_invocations_even_when_names_collide](../../tests/tier1_language_acceptance/sql.rs#L195) — Extraction and execution semantics.
- [sql::quoted_identifiers_preserve_case_while_unquoted_calls_fold_to_lowercase](../../tests/tier1_language_acceptance/sql.rs#L235) — Extraction and execution semantics.

### swift

- [swift::try_await_and_defer_reach_exact_source_callees](../../tests/tier1_language_acceptance/swift.rs#L305) — Extraction and execution semantics.
