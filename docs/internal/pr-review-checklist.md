# PR review evidence appendix (P1–P15)

> **This file is no longer a checklist.** The normative rules live in [`PRACTICES.md`](../../PRACTICES.md); review procedure and verdicts in [`REVIEW.md`](../../REVIEW.md).
>
> This appendix records **why** each rule exists: the corpora, incidents, and measurements that produced it. Numbers belong here (and in `tests/scale_perf/cold_profile_gates.rs` / [`profile.md`](profile.md)), never in the root docs — that is what let the old copy of this checklist drift out of date.

**History.** This file was a 6-section checklist with an 11-row red-flag table. `AGENTS.md` carried a 15-row version of the same practices, and `docs/contributor-checklist.md` a 6-bullet version. The rules were merged into `PRACTICES.md` with stable IDs; the evidence stayed here under matching anchors.

**Corpora cited:** `example/linux`, `example/kafka`, `example/metasfresh-4.9.8b`, `example/discourse`, `example/llvm-project`. Gate baselines are owned by [`tests/scale_perf/cold_profile_gates.rs`](../../tests/scale_perf/cold_profile_gates.rs).

---

## P1 — Typed hot structs, no JSON maps

`symbol.metadata[...]` / `relation.metadata[...]` / `serde_json::json!` per symbol or per call allocates a heap `BTreeMap` plus owned `String` keys on millions of symbols and edges, and stalls the sequential Pass-1 merge.

`Symbol.metadata` and `Relation.metadata` stay `serde_json::Value::Null` unless a rare, language-specific property genuinely needs them. Callable discriminators, roles, parameter identities, and complexity belong in typed struct fields (see `rgctl_plugin_api::Symbol`). Bump `facts_cache::FORMAT_VERSION` whenever the serialized layout changes.

## P2 — Allocation and teardown discipline

`HashMap<Uuid, String>` for file paths, or cloning `(String, NodeType)` keys into multiple maps in `GraphBuilder`, produced multi-GB duplicate heap strings across 1.8M–2.8M nodes plus a multi-second synchronous `drop` stall.

Synchronous teardown of multi-million-entry `GraphBuilder` / tail maps blocked post-index analytics for 1.5–2 s while hash buckets were freed. The fix was dropping those tables on a background thread after the snapshot compiles.

Per-file batching (`begin_file_batch` → `active_tracker_ids` / `active_line_spans` → `end_file_batch`) replaced per-symbol `HashMap::get_mut` and `normalize_path_str(...).into_owned()` churn.

## P3 — `edge.properties` during spill

`SegmentedSpill::append_edge` (via `for_columnar_digest`) discards `edge.properties` entirely, so allocating them during a spilled discover is pure waste — roughly 30M `String` allocations on Linux. Guard insertion with `if self.spill.is_none()` unless a hot column explicitly stores the property.

## P4 — Parsers and CST child walks

`.children(&mut cursor).collect::<Vec<_>>()` inside per-symbol or per-parameter walkers created millions of short-lived `Vec<Node>` heap allocations during CST traversal. Walk children directly in a streaming loop.

Constructing `Parser::new` + `set_language` per file was measurable on ~10⁴-file corpora; `rgctl_plugin_helpers::parse_source` keeps one thread-local parser per Rayon worker.

## P5 — Index once, never scan per item

`symbols.iter().filter(...)` or a parent-chain ancestor walk per call site turned per-file call extraction into `O(calls × symbols)` — measured at >60 s of parse CPU on Java/PHP/C.

Multi-advisory and multi-seed commands (`vuln scan`, `review`, `check`) re-opened `ColumnarGraphSnapshot` and `parked_relations.bin` and re-scanned them per item. `SharedVulnGraphResources` opens each once and pre-indexes lookup keys in `FxHashMap`.

Exact `BetweennessCentrality::compute_unbounded` and `MemoryBackend` hydration on CLI query paths were single-threaded `O(V·E)` stalls, and hydrated multi-GB graphs even when the mmap snapshot already existed. `FlatGraphIndex::from_snapshot_store` plus Rayon-parallel active-pivot `SampledBetweenness` resolves this; `--iterations` must be honoured in both human and `-f json` modes.

## P6 — No silent correctness caps

`limit: Some(N)` on internal `StructuredQuery` / graph scans used for `vuln`, `dead-code`, `review`, or `check` silently drops imports and callers past `N` on medium and large repos. `rgctl` itself has 14,800+ `Import` nodes, so any cap below that truncates its own graph without an error.

## P7 — CLI surface contract

Repo-relative `--file <dir/file.ext>` filters must match on `/` path-segment boundaries (`norm_path == pat || norm_path.ends_with(&format!("/{pat}"))`) identically across `find`, `callers`, `callees`, `relations`, and `blast-radius`; substring matching produces false positives on sibling directories.

Flags (`--iterations`, `--limit`, `--file`, `--class`) must behave identically in human and `-f json` output — a flag honoured in one mode and ignored in the other is a silent correctness bug.

Every command in `docs/releases/*.md` and `skills/` must use valid current flags (e.g. the positional pattern `rgctl -f json find --type function <name>`, never `--name`) and accurate cache/semantics version numbers (`facts_cache::FORMAT_VERSION`, `SEMANTICS_VERSION`).

## P8 — Stream per file, never whole-repo

`collect_nodes_by_type` / `materialize_node` loops during default `discover` or before `--with-cfg` deserialized 950k–1.9M cold `NodeExtension` bincode blobs: +1.2 s wall and +3.5–4.6 GB RSS. The fix was emitting `HotFunctionSummary` from Pass 1 (complexity and structural sketches computing from hot data, touching zero cold extensions) and reading hot columns (`node_type_at`, `node_file_path_str`, `node_ids_for_type`).

Whole-repo `preload_file_sources`, `.par_iter().map(...).collect::<Vec<_>>()` of encoded artifacts, or double `bincode::serialize` multiplied peak RAM — 28+ GiB RSS and +8 GiB swap on `linux --with-cfg`. Read source per `FileWorkGroup` on the worker and drop the file `String`, `Tree`, and `Node`s before the next file.

`--full` walked the directory tree three times; Stage-1 `discovered_files: Arc<[PathBuf]>` is now threaded through Stage 2 (deep) and Stage 3 (`semantic_index`). `save_tracker` must not re-`fs::read` + BLAKE3 every file: `FileExtraction.file_hash` is set from bytes already in memory.

## P9 — Serialize once, stream over a bounded channel

`ControlFlowGraph` and `ProgramDependenceGraph` are serialized **once** per function; byte-for-byte identity against `FunctionAnalysis` and `CfgPdgRecord` is asserted in unit tests. `stable_record_uuid` is computed on the worker so archive writers never `bincode::deserialize` a payload just to read header fields. Batches stream over a bounded `std::sync::mpsc::sync_channel` into `AnalysisStorage` and `StreamingCfgPdgArchiveWriter`.

Spill allocation is reused (`SegmentedSpill` scratch `Vec` + `bincode::serialize_into`, `DEFAULT_SORT_RUN_BYTES` = 256 MiB) instead of a fresh `bincode::serialize` per node/edge. The body-storing `CodeIndex` stays off by default; enabling it produced multi-GB `code_index.json` on default `discover`.

## P10 — Bounded AST and CFG recursion

Unbounded recursive `visit_*` / `walk_*` over tree-sitter `Node`s overflowed worker stacks (SIGABRT) on deep method chains and on 2,500-arm `elsif` ladders in `example/discourse`. Corollary: `O(D × N)` re-walks — when collecting per-function locals across a file, `continue` past child `reset_kinds` function nodes inside an enclosing function, because the outer file walk visits each nested function independently.

## P11 — Deterministic commit (`#125`)

Parallel Pass-2 endpoint resolution is safe only because materialization and commit are sequential. External stub materialization (`ensure_external_stub`), parked-relation recording, and `SegmentedSpill` edge commits must execute in deterministic `(normalized_file_path, relation_index)` order. This is verified by `parallel_pass2_matches_single_thread_snapshot_digest_bit_for_bit`: single-thread and multi-thread runs must produce identical snapshot digests.

Resolution must also prefer concrete definitions over prototypes (`resolve_scoped_callable` / `c_preferred_impl` use `!declaration_ids.contains(id)`), otherwise `.h` declarations shadow `.c` implementations.

## P12 — `[profile]` stage accounting

New `discover` work outside `[profile]` timers creates "dark-matter" wall-time gaps where `index_secs + post_index_secs << wall_secs`, making every later performance comparison meaningless.

Every top-level phase is non-overlapping and wrapped in `DiscoverStageReport`: `file_discover`, `detect_changes`, `index_extract`, `index_graph_build`, `parked_save`, `cold_open`, `topology`, `community`, `community_labels`, `complexity`, `centrality`, `dependency`, `security`, `cfg_total`, `cfg_archive`, `field_write`, `blast_build`, `blast_snapshot`, `macro_index`, `structural_sketch`, `save_analysis`, `save_tracker`, `save_dashboard`, `migration_plan`, and `--full` `semantic_index`. Enforced by `tests/cli_contracts/profile_stage_accounting.rs`.

## P13 — Bodiless declarations and prototype preference

Functions marked `callable_role == "declaration"` (C prototypes, Java interface/abstract methods, TypeScript ambient signatures, Rust trait declarations without bodies) or returning `"Function has no body"` recorded `analysis_error` and inflated failure counts. They now record `CfgSkipReason::BodilessDeclaration`, and pure prototype/interface files skip disk reads and parsing entirely. `try_full_incremental_shortcut` ignores them so warm `--with-cfg` runs still hit the shortcut.

Language-aware discriminator work belongs here too: only format parameter-type tuples where overload disambiguation requires them (skip parameter CST formatting on non-overloaded C definitions that have a body; keep full declaration tuples on prototypes and headers).

## P14 — Typed edges

Ad-hoc string edges bypass `EdgeType` classification, the columnar projection, and every invariant in `graph_correctness` (`INV-3` checks `Calls`/inheritance/`Contains` endpoint legality). Hot paths use declared `EdgeType` variants and node kinds.

## P15 — Tests and stable keys

`rgctl gql` is deprecated. New and migrated tests assert canonical structured JSON verbs or typed Rust snapshot APIs (`ColumnarGraphSnapshot`, `GraphView`, `structured_query`, `AnalysisResults`); building anything on `gql` re-establishes a surface that is scheduled for removal.

`StableNodeKey` facets are **path + name + node_type + qualified_name** — not `start_line`. Prepending blank or comment lines must add/remove zero nodes and edges in `diff_snapshots`; a plugin that puts `@L{line}` into `qualified_name` fails `stable_key_invariance_qe`. Extractors are asserted on structures, not CLI text, and deep-AST regression tests run on a constrained 2 MiB thread stack.

---

## Invariants (fail closed)

`graph_correctness`, `metamorphic_correctness_qe`, `mainframe_plugins_correctness`, and `tier2_query_plugins_correctness` all run `assert_graph_invariants` (`INV-1`..`INV-9`): sorted unique nodes/edges, endpoint legality, `StableNodeKey` consistency, CSR/reverse-index bijection, deterministic `content_digest`, external-stub isolation, byte-span/container inequality, and sibling span distinctness. If an invariant fails, fix the extractor or graph builder — **never** weaken or skip the invariant to go green.

---

## Deprecation status: `rgctl gql`

`rgctl gql` is deprecated and slated for removal. Nothing new is built on it — no tests, docs, skills, workflows, or examples (P15). The deprecation is currently **documentation-only**: the binary still ships the verb and its help text still calls it "experimental".

### Removing the CLI verb (small, safe)

| Blocker | Detail |
|---|---|
| Test binaries invoking the verb | `tests/{c,cpp,csharp,go,groovy,java,javascript,kotlin,puppet,python,ruby,rust,typescript}_langfeatures.rs` (13, each with a `gql()` helper), plus `cross_feature_qe`, `map_collision_qe`, `markdown_context_cli`, `rgctl_no_daemon`, `tier1_vuln_reachability_correctness`, `cold_profile_gates` |
| Help text | `src/cli/mod.rs` says "Experimental graph query language — prefer `find` / `callers` / …"; change to "Deprecated" |
| Help test | `tests/cli_help_ia.rs::gql_help_marks_experimental` asserts the help contains `experimental` **or** `prefer` — it stays green if the new text keeps "prefer", but the test should be renamed and tightened to assert `deprecated` |
| User-facing docs | `skills/rgctl/references/command-encyclopedia.md`, `README.md`, `docs/tier-1-language-support.md` (line about `tests/{id}_langfeatures.rs`) still advertise it |

Migration target for all of the above: `-f json find` / `callers` / `callees` / `relations` / `inventory`, or typed snapshot APIs. The 13 `*_langfeatures.rs` helpers are the bulk of the work; each wraps one query string.

### Removing the crate (`rgctl-gql`) — a separate, larger decision

The CLI verb is not the only consumer. The crate is load-bearing:

- `src/cli/http_serve.rs` uses `rgctl_gql::QueryMacroRegistry` (serve / dashboard macro queries).
- `crates/rgctl-core/src/lib.rs` re-exports it: `pub use rgctl_gql as gql` — so it is **public API** for embedders.
- `crates/rgctl-service`, `crates/rgctl-extraction` depend on it, and `crates/rgctl-extraction/tests/markdown_context_gql.rs`, `markdown_fixture_populate.rs`, `markdown_spec_coverage.rs` parse/execute queries directly.

So delete-the-verb ≠ delete-the-crate. Removing the crate needs an explicit API decision (drop `rgctl-core`'s re-export, replace the serve macro registry, migrate the markdown extraction tests), and until then the crate should be treated as internal-but-public.

