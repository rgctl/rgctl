# Agent instructions for rgctl

## Summary

`rgctl` is a high-performance Rust code knowledge graph for LLM agents: tree-sitter extraction, typed relations, mmap snapshots (RGCL v2), blast-radius / Fast-Leiden communities / Hybrid CPG, and JSON-first CLI (`-f json`).

**Your goal when contributing here:** preserve ingest scale, query correctness, memory discipline, and deterministic artifacts under `.rgctl/` — not add convenience at the cost of Tokio blocking, whole-repo clones, or ungated cold regressions.

> **Looking for how to *use* rgctl on another codebase?** Install skills (`rgctl install --skill`) or copy [docs/agents/USER_AGENTS_TEMPLATE.md](docs/agents/USER_AGENTS_TEMPLATE.md) into *that* repo’s `AGENTS.md`. See [agent skill](https://rgctl.io/docs/guides/agent-skill/) and the [CLI command reference](https://rgctl.io/docs/guides/cli-command-reference/).

---

## Must-follow rules

- **Async vs CPU:** Discover/serve use `tokio`. Do **not** run heavy CPU (parse, graph analytics, CFG) on the async executor — use `spawn_blocking` / Rayon where the pipeline already does.
- **Parallel ingest:** Per-file plugin extraction runs on the discover worker pool. Do not replace with a serial whole-repo walk when parallel ingest exists.
- **Streaming commits:** Emit symbols/relations file-by-file; avoid unbounded `Vec<Relation>` / whole-repo ASTs before commit (`rgctl-extraction` spill patterns).
- **Clone hygiene:** Prefer `&[u8]` / `Cow` / borrows in tree-sitter walkers; `Vec::with_capacity` when sizes are known; no `unwrap()` in library paths.
- **Code practices & review:** Hot-path code must satisfy **[PRACTICES.md](PRACTICES.md)** (P1–P15, normative) — when writing code *and* when auditing a diff. Every PR review on `rgctl` is governed by **[REVIEW.md](REVIEW.md)** (procedure, verdicts, evidence bar, report format).
- **Typed graph:** Respect `EdgeType` / node kinds; do not invent ad-hoc string edges for hot paths.
- **Artifacts:** Session data lives in `{repo}/.rgctl/`. Warm caches invalidate wall-time claims.
- **Constrained discover (opt-in):** Prefer `rgctl discover . --with-limits max-mem-mb=4096,threads=1` (or `RGCTL_WITH_LIMITS`) in containers / cgroups — do **not** change default desktop discover for memory. Soft RSS tripwire at ~95%; smaller spill sort-runs and stream channel when `max-mem-mb` is set. Container smoke: `./scripts/run-container-with-limits-smoke.sh` (`tests/Containerfile`, mounts `example/linux`).
- **Features:** Default semantic embedder is compiled **vocab**. Do not require ONNX / Python ML unless behind an explicit feature (e.g. `semantic-onnx` / `code-daemon`, whose weights are downloaded and cached on demand at runtime).
- **OpenSpec language work:** Cite the OpenSpec starting context that ships with the change proposals (`starting-context.md`) and follow the sections below. It is not in this checkout: `openspec/` here is a gitignored, config-only pointer to the OpenSpec store, and the canonical policy for process and release is this file (`PRACTICES.md` is normative for code rules; `REVIEW.md` for review procedure).
- **Grammar bumps:** When you bump a tree-sitter grammar pin, update that language’s `*-ast-coverage.json` (and add the language to `rgctl-ast-coverage::bundled_specs` for new languages). Unit tests hard-fail the same drift; `cargo check -p rgctl-languages` warns (`RGCTL_AST_COVERAGE_STRICT=1` fails). The [rgctl-website](https://github.com/rgctl/rgctl-website) `/docs/languages/` pages are generated from those JSON files — do not maintain parallel tables under `docs/languages/`. User-facing guides are edited in **rgctl-website** (`docs/guides/`), not here.
- **Releases:** Follow **Releases** below (and [docs/releasing.md](docs/releasing.md)). Do not hand-edit dozens of crate `version =` lines.
- **AI-assisted contributions:** Contributors may use AI coding agents freely. The human author must still review every change and is solely responsible for the PR and its content. Do **not** add AI `Co-Authored-By` / `Assisted-By` / `Generated-By` trailers (or agent emails as author/committer) — PR CI enforces this via `scripts/check-no-ai-commit-trailers.py` (see [CONTRIBUTING.md](CONTRIBUTING.md#ai-coding-tools-and-authorship)). Prefer DCO `Signed-off-by` only.
- **Pre-flight PR gate (mandatory before concluding code changes / PRs):** Always run `./scripts/preflight-pr.sh --quick` (or `./scripts/preflight-pr.sh` / `--full`) before concluding a coding task or opening/updating a PR. This enforces `RGCTL_AST_COVERAGE_STRICT=1`, `cargo fmt --all -- --check`, all CI `cargo clippy` gates (`--lib --bins`, `-p rgctl-analysis`, `-p rgctl-graph -p rgctl-core` with `-D warnings`), and compiles all unit & integration test targets (`--workspace --lib --bins --tests`) so integration tests in `tests/` never break CI.

---

## Context & architecture

- **Discover** walks the tree, runs language plugins (tree-sitter), builds the graph, writes compact caches to `.rgctl/` (`graph.snapshot.bin`). Optional overlays: `--scip`, `--with-git` (churn / `CoChangesWith`); multi-repo: `rgctl merge`.
- **Query** paths are read-oriented and return versioned JSON (`schema_version` on stdout — never scrape stderr). Canonical verbs: `find` / `callers` / `callees` / `relations` / `inventory` (see [Cli Command Reference](https://rgctl.io/docs/guides/cli-command-reference/)). Legacy `rgctl gql` is **deprecated** — do not build workflows, skills, or correctness tests around `gql`.
- **Analysis** (`rgctl-analysis`) projects CSR / callgraph / FastPageRank / Fast-Leiden communities / blast-radius / lazy v3 CFG–PDG (`slice`, `cpg flows`); see [docs/analysis-architecture.md](docs/analysis-architecture.md).
- **Languages:** `crates/rgctl-lang-*` + `rgctl-plugin-api`; register in `languages.toml` (~60 plugins; Tier-1 deep-analysis languages additionally ship `*-ast-coverage.json`). See **Grammar bumps** under Must-follow. Adding a language: [docs/language-testing-guide.md](docs/language-testing-guide.md).

---

## Starting context & performance policy

Applies to all extraction / language / discover hot-path work (and OpenSpec `*-extraction-depth` / `add-*-language-support` changes).

### Implementation model

1. **Async** — existing `tokio` orchestration; offload CPU-heavy work.
2. **Parallel** — discover file pool (`rayon` / workers).
3. **Streaming** — incremental graph commit; match extraction spill/channel patterns.
4. **Idiomatic Rust** — `Result` + `thiserror`; follow `rgctl-lang-java` / `rgctl-extraction` conventions.

### Code practices (normative)

Hot-path code must satisfy **[PRACTICES.md](PRACTICES.md)** — 15 rules (`P1`–`P15`), each with the symptom, the correct shape, and the test that guards it. Audit a diff against them when writing **and** when reviewing.

Scope: `rgctl-extraction`, `rgctl-graph`, `rgctl-analysis`, `rgctl-pipeline`, `rgctl-plugin-*`, `src/cli/discover*`, `src/cli/vuln*`, `src/cli/metrics*`.

Most frequent blockers: **P1** JSON metadata on hot structs · **P5** `O(calls × symbols)` scans · **P8** whole-repo preload or cold `NodeExtension` scans · **P10** unbounded AST/CFG recursion · **P6** silent `limit: Some(N)` correctness caps · **P12** unprofiled discover phases.

When adding extract, graph-commit, CFG, or query code, ask: *does this allocate, scan, or buffer `O(repo)` state where per-file streaming or hot-column indexing suffices?* If yes, stream or pre-index it.

Stage meanings and current linux notes: [docs/internal/profile.md](docs/internal/profile.md) · Why each rule exists (corpora, incidents, numbers): [evidence appendix](docs/internal/pr-review-checklist.md).

### Cold profile (mandatory for scale / perf claims)

1. **Release binary only:** `cargo build --release --bin rgctl`
2. **Delete artifacts:** `rm -rf <corpus>/.rgctl/`
3. **Run from inside the corpus** (`cd example/<corpus> && rgctl discover . -v`) — positional `.` sets session root; `-r` is ignored when `.` is passed.
4. **Logging:** `RUST_LOG=info,profile=info`

Deep stage timings and reference machine notes: [docs/internal/profile.md](docs/internal/profile.md) · corpora: [example/README.md](example/README.md).

### Gate A — cross-language regression

| Corpus | Test gate | Discover | Baseline (+10% tolerance) |
|--------|-----------|----------|------------------------------|
| Linux kernel | `linux_cold_discover_within_baseline` | default | **48 s** wall (2026-11-17; ~40.9 s measured, ~7.4 GB peak footprint) |
| Apache Kafka | `kafka_cold_discover_within_baseline` | default | **9.5 s** wall (2026-11-17; ~8.7 s measured) |
| metasfresh | `metasfresh_cold_discover_within_baseline` | `--full` | **48 s** process elapsed ([pinned corpus](docs/internal/profile.md), M4 Pro, 2026-12-10) |
| Discourse | `discourse_cold_discover_with_cfg_within_baseline` | `-l ruby --with-cfg` | **7 s** wall (2026-11-17; ~4.6 s measured, bounded AST/CFG recursion) |

```bash
cargo build --release --bin rgctl
cargo test --release --test scale_perf linux_cold_discover_within_baseline -- --ignored --nocapture
```

### Gate B — language-scale (~10k source files)

Language changes add (or document) a language-filtered cold discover on a ~10k-file corpus. Record `wall_secs`, `nodes`, `functions`, `index_graph_build` from `[profile] discover summary`; add a gate in `tests/scale_perf/cold_profile_gates.rs` once baselined (+10%).

Fetch: `./scripts/fetch-profile-repos.sh`

| Language | Corpus | Path | Discover | Env override |
|----------|--------|------|----------|--------------|
| **C** | Linux | `example/linux` | default | `RGCTL_LINUX_REPO` |
| **C++** | LLVM | `example/llvm-project` | `-l cpp` on `clang/` | `RGCTL_LLVM_REPO` |
| **C#** | Roslyn | `example/roslyn` | `-l csharp` on `src/` | `RGCTL_ROSLYN_REPO` |
| **Go** | Kubernetes | `example/kubernetes` | `-l go` on `pkg/` `cmd/` | — |
| **Java** | metasfresh | `example/metasfresh-4.9.8b` | `--full` | `METASFRESH_REPO` |
| **JavaScript** | Node.js | `example/node` | `-l javascript` on `test/` | `RGCTL_NODE_REPO` |
| **PHP** | Magento 2 | `example/magento2` | `-l php` | `RGCTL_MAGENTO2_REPO` |
| **Python** | Home Assistant | `example/home-assistant` | `-l python` | `RGCTL_HOME_ASSISTANT_REPO` |
| **Ruby** | Discourse | `example/discourse` | `-l ruby` | — |
| **Puppet** | theforeman | `example/theforeman` | `-l puppet,erb,ruby -e spec,vendor` | `RGCTL_THEFOREMAN_REPO` — smoke corpus (~670 files, not O(10⁴)) |
| **ERB** | *(included in theforeman)* | `example/theforeman` | `-l erb` | *(same corpus — 122 .erb files, 2114 blocks)* |
| **Rust** | rustc | `example/rust` | `-l rust` | `RGCTL_RUST_REPO` |
| **TypeScript** | VS Code | `example/vscode` | `-l typescript` on `src/` | `RGCTL_VSCODE_REPO` |
| **Kotlin** | JetBrains/kotlin | `example/kotlin` | `-l kotlin` (sparse `libraries` `plugins` `analysis`) | `RGCTL_KOTLIN_REPO` |
| **Groovy** | Gradle | `example/groovy` | `-l groovy` | `RGCTL_GROOVY_REPO` |

File counts are approximate (goal **O(10⁴)** sources). Exclude `vendor/`, `node_modules/`, `target/`, `third_party/`.

---

## Profiles, tests, and benches

### Cargo profiles

| Profile | When |
|---------|------|
| default / `dev` | Iterate, unit tests |
| `--release` | Discover wall times, cold gates, any published timing |
| `cargo bench` (`[profile.bench]`) | Criterion microbenchmarks |

### Tests (run what you touched)

| Kind | Command | Practice |
|------|---------|----------|
| Pre-flight PR gate | `./scripts/preflight-pr.sh` (or `--lint`, `--qe`, `--perf`, `--full`) | **Mandatory** before PR / task completion; default runs Tier 1 (`ci-lint.yml`: fmt, clippy, `check-test-hygiene.py`, `RGCTL_AST_COVERAGE_STRICT=1`) + Tier 2 (`ci.yml`: unit & consolidated core suites) |
| Workspace unit tests | `cargo test --workspace --lib` | Private unit tests live in `crates/<c>/src/tests/<mod>_tests.rs` via `#[path]` (0-LOC inline policy) |
| Consolidated suites | `cargo test -p rgctl-test-suite --test conformance\|algorithms\|metamorphic` | In-process conformance (with `expect-test`), algorithms, and metamorphic gates |
| Release CLI goldens | `cargo test --release --test cli_contracts subprocess_golden_path` | CLI surface changes (`CARGO_BIN_EXE_rgctl`) |
| Cold profile gates | `cargo test --release --test scale_perf cold_profile_gates -- --ignored --nocapture --test-threads=1` | Perf / extraction / ingest; **Gate A** for scale-sensitive work |
| Corpora | `./scripts/fetch-profile-repos.sh` | Before ignored gates needing `example/` |

Warm or partial `.rgctl/` **invalidates** cold timings.

### Benches

| Target | Command |
|--------|---------|
| Workspace | `cargo bench` — `parsing`, `graph`, `graph_benchmarks`, `analysis_benchmarks`, `centrality_benchmarks`, `community_benchmarks`, `blast_radius_benchmarks` |
| Snapshot diff | `cargo bench -p rgctl-graph --bench snapshot_diff` |
| Cold diff (linux) | `./scripts/prepare-linux-diff-snapshots.sh` then `linux_cold_diff_within_baseline` — see [profile.md](docs/internal/profile.md#cold-diff-profile-linux-two-ref-pair) |

Baselines and notes: [docs/internal/profile.md](docs/internal/profile.md#snapshot-diff-micro-benchmarks).

**Cold diff ≠ cold discover.** Diff gate times mmap open + digest + `diff_snapshots` on a prepared v7.1↔HEAD pair under `example/linux/.rgctl-diff/`.

---

## Must-read documents

| Doc | Why |
|-----|-----|
| [docs/analysis-architecture.md](docs/analysis-architecture.md) | Graph tiers, spill, CSR |
| [docs/design/lossless-writeback-architecture.md](docs/design/lossless-writeback-architecture.md) | Red-Green `NodeRow` spans, RGCS/RGCT, `rgctl writeback` |
| [docs/design/blast-radius-design.md](docs/design/blast-radius-design.md) | Reachability / SCC |
| [PRACTICES.md](PRACTICES.md) | **Normative** code rules P1–P15 (hot structs, complexity, streaming, bounds, correctness) |
| [REVIEW.md](REVIEW.md) | **Normative** review procedure, verdicts, evidence bar, report format |
| [docs/internal/pr-review-checklist.md](docs/internal/pr-review-checklist.md) | Evidence appendix: why each rule exists (incidents, corpora, numbers) |
| [docs/internal/profile.md](docs/internal/profile.md) | Cold profile deep dive |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Setup, tests, PR norms |
| [docs/contributor-checklist.md](docs/contributor-checklist.md) | Language / feature checklist |
| [docs/language-testing-guide.md](docs/language-testing-guide.md) | New-language test locations, asserts, Tier 1 matrix |
| [semantic search](https://rgctl.io/docs/guides/semantic-search/) | Embedders (if touching semantic) |
| [docs/releasing.md](docs/releasing.md) | Version bump + GitHub Release tags |
| `starting-context.md` (ships with the OpenSpec change proposals) | OpenSpec pointer (canonical policy is this file) |

---

## Releases

When asked to cut or bump a release, use the lockstep tooling — full detail: [docs/releasing.md](docs/releasing.md).

| Rule | Detail |
|------|--------|
| **One version** | SSOT is `[workspace.package] version` in root `Cargo.toml`. Crates use `version.workspace = true`. Do **not** sed/`version =` across every crate by hand. |
| **Bump TOMLs only** | `./scripts/bump-version.sh patch` (or `minor` / `major` / `X.Y.Z`). Syncs workspace version, `[workspace.dependencies]` path pins, and README release links. |
| **Bump + tag + push** | `cargo release patch --workspace` (dry-run), then `--execute` when the user wants commit/tag/push. Config: [`release.toml`](release.toml) (`shared-version`, `publish = false`, tag `v{{version}}`). Needs a **clean** git tree. |
| **Tools** | `cargo install cargo-edit cargo-release --locked` if missing. |
| **GitHub Release** | Pushing `v*` runs [`.github/workflows/release.yml`](.github/workflows/release.yml) (binaries). Add `docs/releases/vX.Y.Z.md` for curated notes. |
| **No crates.io** | `publish = false` — do not `cargo publish` unless the user explicitly asks to enable it. |
| **Commits / tags / push** | Only when the user explicitly requests them (same standing rule as other git ops). Prefer preparing the bump + release notes and stopping for the user to commit/sign/tag if they GPG-sign locally. |

---

## Build and day-to-day commands

```bash
cargo build --release --bin rgctl
./target/release/rgctl --version
cargo test
```

Dashboard UI changes:

```bash
./scripts/build-dashboard.sh   # or dashboard/ npm ci && npm run build
cargo build --release
```

Code-daemon / ONNX weights: downloaded on demand to the local cache (`RGCTL_MODEL_CACHE_DIR` or platform cache dir) on first `--embedder code-daemon` use (no Git LFS required).

Dogfood fixtures: `rgctl-tests/` (e.g. ecommerce-*). Consumer agent pack: `rgctl install --skill --tools cursor`.

---

## See also

- [docs/README.md](docs/README.md) — docs hub
- [docs/agents/USER_AGENTS_TEMPLATE.md](docs/agents/USER_AGENTS_TEMPLATE.md) — paste into *other* repos
- [docs/json-api.md](docs/json-api.md) — JSON schemas for CLI output
