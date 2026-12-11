# Code practices (normative)

What makes code correct and fast in `rgctl`. Applies both **while writing** a hot-path change and **while reviewing** one. Rules are stable IDs (`P1`–`P15`) so `AGENTS.md`, `REVIEW.md`, PR comments, and review reports can cite them without restating them.

**Precedence:** `PRACTICES.md` defines what is correct. [`REVIEW.md`](REVIEW.md) defines how to review and what blocks. [`AGENTS.md`](AGENTS.md) defines process and gates. If two of them disagree, fix the disagreement in the same PR — do not resolve it locally.

**These rules exist because they already broke at scale.** The corpora, incidents, and numbers behind each one live in the [evidence appendix](docs/internal/pr-review-checklist.md) (`P1`…`P15` anchors). Root docs stay number-free on purpose so they cannot rot.

---

## Scope

Rules apply to the hot paths below. Outside them (docs, release tooling, some dashboard plumbing), rules apply only when the diff visibly allocates, scans, or buffers per-node or per-repo state.

| Path | Why hot |
|---|---|
| `crates/rgctl-extraction/`, `crates/rgctl-pipeline/` | Per-file pass-1/pass-2, spill, streaming commit on every symbol |
| `crates/rgctl-graph/` | CSR/columnar build over millions of nodes; snapshot digest |
| `crates/rgctl-analysis/` | CFG/PDG, centrality, communities, query scans |
| `crates/rgctl-plugin-*`, `crates/rgctl-lang-*` | Tree-sitter walkers running once per file per language |
| `src/cli/discover*`, `src/cli/vuln*`, `src/cli/metrics*` | Correctness scans over the whole graph |

Ingest scale to keep in mind when reading the rules: the reference corpora are ~10⁴ files and 10⁵–10⁶ nodes. Work that is "fine on a fixture" is not evidence.

---

## Rules

Severity: **B** = blocking (reviewer must raise it, PR cannot merge unexplained) · **A** = advisory.

| ID | Sev | Do | Don't | Guard |
|----|-----|----|-------|-------|
| **P1** | B | Put discriminators, roles, parameter identity, language, complexity in typed fields (`Option<Box<str>>`, `Cow<'static, str>`, `u8`, `bool`, bitflags); bump `facts_cache::FORMAT_VERSION` on layout change | Populate `symbol.metadata[...]` / `relation.metadata[...]` (`serde_json::Map`/`BTreeMap`) or `serde_json::json!` per symbol or `Calls` edge | — |
| **P2** | B | Borrow into pass-1 (`add_symbol_with_prep`); intern `file_id: u32`; key secondary maps by `Uuid` in `FxHashMap`; one flush per file via `begin_file_batch`/`end_file_batch`; drop multi-million-entry builders on a background thread | Per-symbol `String::from`/`to_string()`, duplicate `(String, NodeType)` map keys, per-symbol `HashMap::get_mut`, or a synchronous multi-second table drop after compile | — |
| **P3** | B | Guard property insertion with `if self.spill.is_none()` unless a hot column stores it | Allocate `edge.properties` during spilled discover | — |
| **P4** | A | Use `rgctl_plugin_helpers::parse_source` (thread-local parser per worker); stream `node.children(&mut cursor)` in a loop | `Parser::new` per file; `.collect::<Vec<_>>()` on CST children inside per-symbol walkers | — |
| **P5** | B | Index once per unit of work: `CallFileIndex` + `ScopeStack` per file (`push_call_relation_from_indexed`); open sidecars once per command (`SharedVulnGraphResources`); on CLI query paths use `FlatGraphIndex::from_snapshot_store` + Rayon-parallel `SampledBetweenness` | `symbols.iter().filter(...)` or parent-chain walks per call site; re-opening/re-scanning a sidecar per advisory or seed; single-threaded `BetweennessCentrality::compute_unbounded` or `MemoryBackend` hydration when an mmap snapshot exists | — |
| **P6** | B | Stream hot columns with **no** `limit` on internal correctness scans (`vuln`, `dead-code`, `review`, `check`) | `limit: Some(5_000)` (or any cap) on `Import`, caller, or seed scans | — |
| **P7** | B | Match repo-relative `--file` on `/` segment boundaries; keep every flag (`--file`, `--iterations`, `--limit`, `--class`) identical in human and `-f json` output; document only flags that exist | Substring path matching; a flag honoured in one output mode and ignored in the other; docs/release notes using a non-existent flag (e.g. `--name`) | `tests/cli_contracts/` (`cli_output`, `subprocess_golden_path`) |
| **P8** | B | Stream file-by-file: read source per `FileWorkGroup`, materialize only that file's nodes, drop them before the next; set `file_hash` from bytes already in memory; thread `discovered_files` through `--full` stages | Whole-repo `preload_file_sources`, `collect_nodes_by_type(Function)` on default discover, cold `NodeExtension` deserialization, re-reading + re-hashing every file in `save_tracker`, walking the tree more than once | — |
| **P9** | B | Serialize records once; stream over a bounded `sync_channel`; reuse spill scratch via `bincode::serialize_into`; keep body-storing `CodeIndex` off by default | Double-encoding `(CFG, PDG)`, `.collect::<Vec<_>>()` of encoded records, `bincode::deserialize` on archive writers just to read a header, fresh `serialize` per node/edge | — |
| **P10** | B | Explicit iterative `Vec<(Node, …)>` stacks capped at `MAX_AST_WALK_DEPTH = 2048` (skip nested `reset_kinds` subtrees); iterative `if`/`elsif` lowering; `MAX_CFG_STATEMENT_DEPTH = 1024` with a one-time warn and flat fallback | Unbounded recursive `visit_*`/`walk_*`; `O(D × N)` nested-function re-walks; stack overflow on worker threads | deep-AST tests on a 2 MiB stack |
| **P11** | B | Resolve endpoints in parallel over path-sorted chunks, then materialize stubs and commit edges **sequentially** in `(normalized_file_path, relation_index)` order | Mutating stub/edge order across threads; letting `.h` prototypes shadow `.c` implementations | `parallel_pass2_matches_single_thread_snapshot_digest_bit_for_bit` |
| **P12** | B | Wrap every top-level `discover`/`--full` phase in `DiscoverStageReport` | Leaving unprofiled phases between `run_start`, `index_secs`, and `post_index_secs` | `tests/cli_contracts/profile_stage_accounting.rs` |
| **P13** | A | Skip bodiless declarations as `CfgSkipReason::BodilessDeclaration`; prefer implementations (`!declaration_ids.contains(id)`) over prototypes | Counting bodiless declarations as `analysis_error`; parsing/reading prototype-only files for CFG; letting a declaration win over a definition | — |
| **P14** | B | Use `EdgeType` and the declared node kinds | Inventing ad-hoc string edges on hot paths | `graph_correctness` (`INV-3`) |
| **P15** | B | Test canonical `-f json` verbs (`find`, `callers`, `callees`, `relations`, `inventory`, `blast-radius`, `inspect`, `slice`, `cpg`, `security`, `clones`, `semantic`, `review`) or typed snapshot APIs; assert extracted structures and identity | Executing `rgctl gql` (deprecated, removal pending — no new tests, docs, skills, or workflows on it); asserting on CLI text; putting `@L{line}` or line numbers into `qualified_name` | `scripts/check-test-hygiene.py`, `stable_key_invariance_qe`, `graph_correctness` |

An empty `Guard` cell means the rule is reviewer judgment today — see [Enforcement](#enforcement).

---

## Waivers

A rule that genuinely does not apply must say so where the next reader will look:

```rust
// PRACTICES P8: n/a — single synthetic node, no per-file loop.
```

and one line in the PR description. Silent deviation is the only forbidden move. "I measured it and it's fine" is not a waiver: measurements go in the PR body as evidence per [`REVIEW.md`](REVIEW.md) §6.

## Enforcement

Rules should migrate from prose to CI where a cheap mechanical check exists. An empty `Guard` cell is an invitation — a PR that adds the first guard for a rule is a good contribution.

**Active Tier-1 mechanical guards (`scripts/check-test-hygiene.py`, backed by shrinking `scripts/test-hygiene-allowlist.json`):**
- **P15 (`no-gql`):** rejects any new test file invoking deprecated `rgctl gql`.
- **Test layout hygiene (#294):** enforces the 0-LOC inline `#[cfg(test)]` policy in production `.rs` files (move unit tests to `crates/<c>/src/tests/<mod>_tests.rs` via `#[path]`), keeps root `Cargo.toml` at `autotests = false` with only the approved grouped harnesses (`cli_contracts`, `scale_perf`, `graph_correctness`), and keeps `crates/rgctl-test-suite/` in-process.

Remaining candidates, in order of value:

| Rule | Proposed guard |
|---|---|
| P6 | test scanning `src/cli/{vuln,review,metrics}*` and `rgctl-analysis` for `limit: Some(` |
| P1 | test scanning hot crates for `metadata[` / `serde_json::Map` |

Grep-style guards need an explicit allowlist escape (a `// PRACTICES P6: waived — <reason>` comment on the line or the block) so a legitimate exception does not force a test rewrite.

## Change control

- **Adding a rule** requires: a real regression or incident reference, a severity, and a correct shape that is narrower than "be careful." If it has no incident, it is a preference → `rustfmt.toml` / `clippy` config, not here.
- **Removing a rule** requires the guard that replaced it (or a decision that the class of bug is gone).
- **Changing a `B` rule** requires maintainer review on the rule change itself, separately from the PR that motivated it.
- **Cap: 20 rules.** At the cap, a new rule retires an old one. The catalog is a priority list, not an archive.

## Not in scope here

| Topic | Where it lives |
|---|---|
| Style, formatting, lint nits | `rustfmt.toml`, `clippy` (CI-enforced) |
| Architecture rationale, algorithms, data formats | [`docs/design/`](docs/design/README.md), [`docs/analysis-architecture.md`](docs/analysis-architecture.md) |
| Build, test, release, preflight gates | [`AGENTS.md`](AGENTS.md), [`CONTRIBUTING.md`](CONTRIBUTING.md) |
| Review procedure, verdicts, report format | [`REVIEW.md`](REVIEW.md) |
| Why a rule exists (corpora, incidents, numbers) | [evidence appendix](docs/internal/pr-review-checklist.md) |

## Sources of truth

Do not restate values from these files; link them.

| Value | Owner |
|---|---|
| Cold wall/RSS baselines, Gate A/B numbers | `tests/scale_perf/cold_profile_gates.rs` · [`docs/internal/profile.md`](docs/internal/profile.md) |
| `[profile]` stage names and semantics | [`docs/internal/profile.md`](docs/internal/profile.md) |
| Which tests to run for a touched area | [`docs/contributor-checklist.md`](docs/contributor-checklist.md) §4 |
| Language tiers and test matrix | [`docs/language-testing-guide.md`](docs/language-testing-guide.md) |
| JSON output shapes | [`docs/json-api.md`](docs/json-api.md) |
