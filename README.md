<div align="center">

# rgctl

**A fast, deterministic code knowledge graph & hybrid CPG for LLM agents, refactoring, and static analysis.**

[![Release](https://img.shields.io/github/v/release/rgctl/rgctl?style=for-the-badge&logo=github&color=0ea5e9)](https://github.com/rgctl/rgctl/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/rgctl/rgctl/total?style=for-the-badge&logo=github&color=22c55e)](https://github.com/rgctl/rgctl/releases)
[![Stars](https://img.shields.io/github/stars/rgctl/rgctl?style=for-the-badge&logo=github)](https://github.com/rgctl/rgctl/stargazers)
[![Discord](https://img.shields.io/badge/discord-join-5865F2?style=for-the-badge&logo=discord&logoColor=white)](https://discord.gg/FVMcqbe4U)
[![License: MIT](https://img.shields.io/badge/license-MIT-green?style=for-the-badge)](LICENSE)

[![CI](https://img.shields.io/github/actions/workflow/status/rgctl/rgctl/ci-lint.yml?branch=main&style=flat-square&label=CI)](https://github.com/rgctl/rgctl/actions)
[![Docs](https://img.shields.io/badge/docs-rgctl.io-2563eb?style=flat-square&logo=readthedocs&logoColor=white)](https://rgctl.io/)
[![Conformance](https://img.shields.io/badge/conformance-ckg--correctness-0f766e?style=flat-square&logo=github)](https://github.com/rgctl/ckg-correctness)
[![Rust](https://img.shields.io/badge/rust-1.99%2B-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-555?style=flat-square)](https://github.com/rgctl/rgctl/releases/latest)
[![Languages](https://img.shields.io/badge/languages-69%20compiled%20plugins-8b5cf6?style=flat-square)](https://rgctl.io/docs/languages/)
[![Agents](https://img.shields.io/badge/agents-Cursor%20%7C%20Claude%20%7C%20Codex%20%7C%20Antigravity-111827?style=flat-square)](https://rgctl.io/docs/guides/agent-skill/)

[Quick Start](#quick-start) · [Why `rgctl`?](#why-rgctl) · [Architecture](#architecture) · [Capabilities](#capabilities) · [Correctness](#correctness--conformance) · [Benchmarks](#battle-tested-at-scale) · [Agent Skills](#use-with-coding-agents) · [Docs](#documentation)

</div>

---

`rgctl` indexes a repository once into a memory-mapped columnar knowledge graph (`.rgctl/graph.snapshot.bin`) and answers structural, control/data-flow, security, and PR-impact questions in milliseconds — returning compact, versioned JSON (`-f json`) designed for coding agents and CI gates instead of grepping raw files.

**What the R stands for:** **R**ust · **R**eachability · **R**ich graph (37 node kinds, 34 typed relations, two-tier Hybrid CPG, zero-copy mmap snapshots).

<p align="center">
  <a href="docs/videos/user-guide-cli.mp4">
    <img src="docs/videos/user-guide-cli.gif" alt="rgctl CLI showcase — discover, blast-radius, communities, CPG slicing, clones, semantic search & agent skills" width="100%" />
  </a>
</p>

---

## Quick Start

### 1. Install

**Prebuilt binary** (macOS / Linux — 8 platform archives including Linux musl & Windows on [GitHub Releases](https://github.com/rgctl/rgctl/releases/latest)):

```bash
curl -fsSL https://rgctl.io/install.sh | sh
rgctl --version
```

**Or build from source** (Rust **1.99+**, no Git LFS required):

```bash
git clone https://github.com/rgctl/rgctl.git
cd rgctl
cargo build --release --locked --bin rgctl
# If ort/ONNX link fails on your platform, add: --no-default-features
export PATH="$PWD/target/release:$PATH"
```

Full install options & troubleshooting: **[docs/installation.md](docs/installation.md)**.

### 2. Index once, then query

```bash
# Index the repository (or use `rgctl update` / `rgctl watch` after edits)
rgctl discover .

# Symbol lookup, references & cross-file callers
rgctl -f json find "*Service*" --file "src/*.rs" --type struct --limit 20
rgctl -f json refs QueryArgs
rgctl -f json callers clearCart --class CartService --depth 2

# Upstream impact before editing a symbol
rgctl -f json blast-radius 'CartService::clearCart'

# On-demand statement-level CFG / PDG / program slicing (no upfront --with-cfg needed)
rgctl -f json inspect checkout --class OrderService cfg
rgctl -f json slice src/service/OrderService.java --line 52 --variable cart --with-alias

# Workspace architecture: prod vs. test LOC, runtime deps & module dependency cycles
rgctl -f json inventory --by crate
rgctl -f json relations --edge depends-on --dep-scope runtime --from-type module --to-type module
rgctl -f json relations --edge calls --group-by module --cycles

# Local PR call-path impact & security/threat-model analysis
rgctl -f json review paths --base-ref origin/main --head-ref HEAD
rgctl -f json vuln scan
```

### 3. Plug into your coding agent

```bash
rgctl install --skill --tools cursor,claude,codex,antigravity,agents
```

---

## Why `rgctl`?

| Dimension | Grep & file dumps | `rgctl` |
|---|---|---|
| **“Who calls X transitively?”** | Dozens of greps + manual file reads | 1–2 queries (`callers`, `blast-radius` over precomputed SCC reachability) |
| **Type, field & constant usages** | Text matches full of comments & name collisions | Typed `refs` + fail-closed receiver & override resolution (`Overrides`, chained `obj.field.m()`) |
| **Control & data flow** | Manual line-by-line reading | Lazy per-function `slice`, `cpg flows`, `inspect` (CFG / PDG / post-dominators / operands) |
| **Context tokens** | Whole files dumped into prompt | Deterministic, compact `-f json` payloads (`schema_version`) |
| **PR & refactoring safety** | Blind diffs, missed call-path regressions | `review paths` (worktree-safe), `relations --group-by module --cycles`, `check` CI gates |
| **Agent error recovery** | Raw exit codes or unstructured stderr | Structured JSON envelopes (`ok: false`, `error_code`, `candidates`, `recovery_command`) |

---

## Architecture

`rgctl` uses a **two-tier Hybrid CPG** that keeps repo-wide discovery fast and memory-bounded while computing deep intraprocedural flow lazily on demand:

```mermaid
flowchart LR
    Src["Sources (69 langs)<br/>Manifests · Git · SCIP"] --> Extract["Parallel Single-Pass<br/>Tree-Sitter Extract<br/>(KindDispatchTable + ScopeStack)"]
    Extract --> Spill["Streaming Segmented Spill<br/>+ Content-Addressed FileFacts"]
    Spill --> LRepo["L_repo: graph.snapshot.bin<br/>(mmap Columnar RGCL v2 + CSR<br/>37 NodeTypes · 34 EdgeTypes)"]
    Src -. "On demand (slice / inspect / cpg)" .-> LProc["L_proc: Lazy Sidecars<br/>CFG · PDG · FunctionOperands<br/>AST Skeleton · Lossless CST"]
    LRepo --> Queries["JSON CLI & Agent Skills<br/>find · refs · callers · blast-radius<br/>review · vuln · clones · metrics"]
    LProc --> Queries
    LRepo --> UI["Universe 3D Dashboard<br/>(rgctl serve --open)"]
```

- **Zero-copy queries:** `graph.snapshot.bin` is memory-mapped with hot columnar arrays (`NodeRow` / CSR adjacency) and cold extensions only touched when needed.
- **Bounded memory & streaming commits:** Parallel per-file extraction spills into sorted segments and flushes snapshots atomically via a streaming 256 KiB `BufWriter`. In containers/cgroups, pass `--with-limits max-mem-mb=4096,threads=1` (or `RGCTL_WITH_LIMITS`).
- **Sub-100 ms incremental refresh:** `rgctl update` and `rgctl watch` re-extract only changed files via content-addressed `FileFacts` caching.

Deep dives: **[Analysis Architecture](docs/analysis-architecture.md)** · **[Graph Storage Architecture](docs/graph-storage-architecture.md)** · **[Lossless Writeback](docs/design/lossless-writeback-architecture.md)**.

---

## Capabilities

### Code Intelligence & Refactoring
- **Exact symbol & reference queries:** `find` (deterministic ordering, repo-relative `--file` and `--scope` globs, namespace-prefix import matching), `refs` (type annotations, struct literals, enum variants, fields, constants, imports), `callers`, `callees`, and seedless `relations`.
- **Deep receiver & dispatch resolution:** Unified `Calls` policy across serial and parallel extraction, C3 MRO override resolution (`relations -e overrides`), chained field-access dispatch (`this`/`self.a.b.m()`, `param.field.m()` across Rust, Go, Java, C#, TypeScript, Kotlin, Python, and C++), fluent builder chains, and Rust split-`impl` `self.method()` resolution across sibling files.
- **Workspace & module architecture:** Manifest dependency extraction (`Cargo.toml`, `pyproject.toml`, `composer.json`, `Gemfile`, `*.csproj`, Gradle `project(':...')`, npm/Maven) with `--dep-scope runtime|dev|build|peer`, `--group-by module|dir|file --cycles` cut-set matrices, and per-crate / per-directory production vs. test LOC in `inventory`.

### Hybrid CPG, Slicing & Clones
- **Lazy CFG/PDG & program slicing:** `slice` (`--with-alias`, `--taint`), `inspect` (`cfg`, `pdg`, `dominance`), and `cpg flows` build and cache single-function CFG/PDG + source-native `FunctionOperands` on demand without requiring upfront whole-repo CFG generation.
- **Shared runtime reachability:** Combines source graph, CFG, and PDG to resolve runtime invocation candidates (interfaces, callbacks, method values, build-tagged alternatives) while keeping inferred runtime candidates separate from direct `Calls` edges.
- **Clones & dead code:** Type-1 exact (`code_hash`), Type-2 Bloom LSH, and Type-3/4 SESE + 1-WL fragment clones (`clones`), plus reachability-based `dead-code`.

### PR Review, Multi-Repo Merge & CI Policy Gates
- **Temporal PR analysis:** `review paths`, `review check` (`pr-check`), and `review export` compute added/removed call paths and blast-radius deltas between refs — including automatic checkout-root normalization across detached `git worktree` snapshots.
- **Multi-repo & overlays:** Park-and-resolve cross-repo linking (`rgctl merge`), SCIP precision overlays (`discover --scip`), git churn & co-change coupling (`discover --with-git` → `metrics --churn`, `relations -e cochangeswith`), and policy checks (`check`).

### Security, OSV Vulnerability Triage & Threat Modeling
- **Reachable CVE/OSV triage:** `vuln fetch/scan/triage/analyze` and `deps` match lockfiles against OSV advisories, trace transitive call-site reachability, and export **SARIF 2.1.0** and **OpenVEX** PURLs.
- **Threat modeling & taint:** `vuln threat-model` generates attack-surface inventories, Mermaid DFDs, and evidence-backed STRIDE candidates; `taint` runs sink-first taint tracing with declarative YAML rule packs.

### Universe 3D Dashboard, Semantic Search & Lossless Writeback
- **Universe architecture UI:** Run `rgctl discover . --with-universe && rgctl serve --open` for an interactive 3D spatial architecture explorer with Fast-Leiden communities, FastPageRank hotspots, per-kind 3D tinting, kind captions, and zero-cache-bleed HTTP headers.
- **Offline-first semantic search:** Default compiled `vocab` embedder works completely offline. Opt in to `--embedder code-daemon` for neural embeddings via streaming SHA-256-verified on-demand ONNX weight downloads (no Git LFS; supports local mirrors and air-gapped `--model <path>`).
- **Lossless writeback:** `rgctl writeback` reconstructs, verifies, and patches Tier-1 sources from RGCS/RGCT concrete syntax tree sidecars (`discover --lossless`).

---

## Correctness & Conformance

Most code-graph tools rely on fragile name-matching heuristics that silently hallucinate cross-file edges on overloaded or dynamic code. `rgctl` treats graph correctness as a formal, testable contract:

- **24-language Tier-1 correctness suite:** Every Tier-1 language ships a bi-directionally verified `*-ast-coverage.json` manifest (`RGCTL_AST_COVERAGE_STRICT=1`) and receiver-binding / override / lexical-shadowing conformance contracts (strictly fail-closed on unknown or ambiguous receivers).
- **Independent, tool-agnostic conformance suite ([`rgctl/ckg-correctness`](https://github.com/rgctl/ckg-correctness)):** `rgctl` is evaluated against an open, tool-agnostic three-track conformance harness (`cpg`, `reachability`, `dynamic_witness`) with:
  - A minimal TOML-loaded **External Adapter SPI** (with `rgctl`'s adapter externalized in [`rgctl/correctness-adapter-rgctl`](https://github.com/rgctl/correctness-adapter-rgctl)) and mathematical anti-gaming baselines (`empty-graph` / `complete-graph`).
  - Compiler-backed conformance suites for **Go** (117 reachability configurations + 30 CPG fixtures) and **Java JDK 8–25 LTS** across all three tracks.
  - Closed-loop CI coverage gates verifying **Proofs ↔ Correctness Tests ↔ Live Dynamic Witnesses** and single-edge mutation non-vacuity.

---

## Battle-Tested at Scale

Cold `--release` discover benchmarks on real-world repositories (see [AGENTS.md](AGENTS.md) Gate A/B and [docs/internal/profile.md](docs/internal/profile.md) for hardware notes and exact commands):

| Corpus | Language | Scope | Scale | Cold Discover (wall) |
|---|---|---|---|---:|
| **Linux kernel** | C | full tree | ~72.4k files · 1.85M nodes | **~47.0 s** (baseline 48 s) |
| **metasfresh** | Java | `--full` (CFG + Universe) | ~11.1k files · 990k nodes | **~34.5 s** discover (48 s gate) |
| **rustc** | Rust | `-l rust` | ~37.6k files · 487k nodes | **~16.6 s** (baseline 25 s) |
| **Roslyn** | C# | `src/` (`-l csharp`) | ~18.1k files · 448k nodes | **~18.3 s** (baseline 22 s) |
| **VS Code** | TypeScript | `src/` (`-l typescript`) | ~9.0k files · 845k nodes | **~15–20 s** |
| **Home Assistant** | Python | `-l python` | ~18.6k files · 586k nodes | **~10.8 s** (baseline 15 s) |
| **LLVM (`clang/`)** | C++ | `clang/` (`-l cpp`) | ~11.2k files · 257k nodes | **~9.4 s** (baseline 12 s) |
| **Apache Kafka** | Java | default | ~6.9k files · 275k nodes | **~9.0 s** (baseline 10 s) |
| **JetBrains/kotlin** | Kotlin | sparse (`-l kotlin`) | ~19.5k files · 257k nodes | **~8.2 s** (baseline 15 s) |
| **Gradle** | Groovy | `-l groovy` | ~7.7k files · 140k nodes | **~4.7 s** (baseline 8 s) |
| **Discourse** | Ruby | `-l ruby` / `--with-cfg` | ~12.2k files · 87k–97k nodes | **~3.1 s** / **~5.3 s** CFG |
| **Kubernetes** | Go | `pkg/` `cmd/` (`-l go`) | ~5.6k files · 133k nodes | **~4.5 s** |
| **k8s-website** | Markdown | `-l markdown` | ~19.7k files · 96k nodes | **~3.0 s** (baseline 9 s) |
| **Node.js (`test/`)** | JavaScript | `test/` (`-l javascript`) | ~9.0k files · 134k nodes | **~1.9 s** / **~3.1 s** CFG |

---

## Use with Coding Agents

Install the bundled **4-skill agent pack** (`rgctl`, `rgctl-review`, `rgctl-migrate`, `rgctl-vuln`) and slash commands across **39 coding agent adapters** (`rgctl install --list-agents`), including Cursor, Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot, and `.agents/`:

```bash
rgctl install --skill --tools cursor,claude,codex,antigravity,agents
```

| Skill | Purpose |
|---|---|
| **`rgctl`** | Primary code-intelligence router: acquires `.rgctl/` and routes architecture, callers, refs, blast-radius, slicing, clone, community, and semantic questions to `-f json` commands. |
| **`rgctl-review`** (`/rgctl:review`) | Local PR/branch review (`review paths`, `review check`, blast radius) generating `REVIEW_REPORT.md` + a four-section verdict without posting externally. |
| **`rgctl-migrate`** | Structural migration roadmaps (e.g., `javax` → `jakarta`, Quarkus/Spring upgrades, Strangler-Fig service cuts) using manifest scopes, module cut-sets, and LOC inventories. |
| **`rgctl-vuln`** | OSV/CVE reachability triage, lockfile matching, OpenVEX/SARIF 2.1.0 output, and Mermaid DFD + STRIDE threat modeling. |

- **JSON contract for agents & scripts:** Always pass **`-f json`** (or `RGCTL_FORMAT=json`). Both results (`schema_version`) and structured errors (`ok: false`, `error_code`, `candidates`, `recovery_command`) are emitted on `stdout` ([docs/json-api.md](docs/json-api.md)). Never scrape `stderr`.
- **Application repo template:** Copy [docs/agents/USER_AGENTS_TEMPLATE.md](docs/agents/USER_AGENTS_TEMPLATE.md) into your application repo's `AGENTS.md`. See also the [Agent Skill Guide](https://rgctl.io/docs/guides/agent-skill/).

---

## Command Reference

Commands are grouped across six core categories (`rgctl --help`). Full flag reference: **[CLI Command Reference](https://rgctl.io/docs/guides/cli-command-reference/)**.

| Group | Purpose | Commands |
|---|---|---|
| **Lifecycle** | Index, refresh, watch, merge repos, serve UI, diff snapshots | `discover`, `status`, `update`, `watch`, `merge`, `serve`, `diff` |
| **Query** | Symbols, callers/callees, typed refs, edges, LOC & census | `find`, `refs`, `callers`, `callees`, `relations`, `inventory` |
| **Analysis** | Impact, CFG/PDG slicing, clones, dead code, metrics, semantic | `blast-radius`, `slice`, `inspect`, `cpg`, `clones`, `dead-code`, `metrics`, `communities`, `semantic` |
| **Security** | OSV CVE triage, lockfiles, threat modeling, sink-first taint | `vuln`, `deps`, `taint`, `security` |
| **Policy** | PR call-path deltas, composed review & CI gates | `review` (`paths` / `check` / `export`), `check` |
| **Meta & Writeback** | Exports, agent pack install, completions, lossless CST patch | `export`, `install`, `completions`, `writeback` |

---

## Languages

`rgctl` ships **69 compiled language plugins** registered in [`languages.toml`](languages.toml) (no per-language build flags required):

- **Tier-1 deep-analysis & CFG/PDG languages (24 grammar-verified + Mainframe):** Single-pass `ScopeStack` + `KindDispatchTable`, 100% bi-directionally verified `*-ast-coverage.json` (`RGCTL_AST_COVERAGE_STRICT=1`), complexity, CFG/PDG, C3 MRO, and framework catalogs:
  **Bash, C, C++, C#, Dart, Elixir, ERB, Go, Groovy, HCL / Terraform, Java, JavaScript, Kotlin, Lua, Markdown, PHP, Puppet, Python, Ruby, Rust, Scala, SQL, Swift, TypeScript**, plus enterprise mainframe extractors (**COBOL, PL/I, JCL**).

<details>
<summary><strong>Tier-2 declarative <code>tags.scm</code> query languages (42 compiled plugins)</strong></summary>

**Ada, Apex, Clojure, CMake, CSS, CUDA, D, Elisp, Elm, Erlang, Fortran, F#, GDScript, Gleam, GLSL, GraphQL, Haskell, HTML, JSON, Julia, Make, MATLAB, Nix, Objective-C, OCaml, Odin, Pascal / Delphi, Perl, PowerShell, Prisma, Protobuf, R, Racket, Scheme, Solidity, Starlark / Bazel, Svelte, TOML, Verilog / SystemVerilog, VHDL, YAML, Zig**.

</details>

Per-language AST coverage tables are generated directly from `*-ast-coverage.json` at **[rgctl.io/docs/languages/](https://rgctl.io/docs/languages/)** — see also [Tier 1 Language Support](docs/tier-1-language-support.md) and [Tier 2 Language Support](docs/tier-2-language-support.md).

---

## Documentation

| Document | Purpose |
|---|---|
| [Installation](docs/installation.md) | One-line install, source builds, PATH & offline model cache setup |
| [Introduction](docs/Introduction.md) | Concepts, architecture overview & capability map |
| [Guides](https://rgctl.io/docs/guides/) · [CLI Reference](https://rgctl.io/docs/guides/cli-command-reference/) | Step-by-step feature guides & full CLI taxonomy |
| [User Guide](docs/user-guide.md) | End-to-end CLI walkthrough on `rgctl-tests/ecommerce-java` |
| [JSON API](docs/json-api.md) | `-f json` schemas, `schema_version`, structured error envelopes |
| [Analysis Architecture](docs/analysis-architecture.md) · [Graph Storage](docs/graph-storage-architecture.md) | Two-tier Hybrid CPG, CSR projections, spill & columnar snapshots |
| [Tier 1](docs/tier-1-language-support.md) · [Tier 2](docs/tier-2-language-support.md) | Language extraction architecture & coverage contracts |
| [Docs Index](docs/README.md) | Complete documentation map |
| [AGENTS.md](AGENTS.md) · [PRACTICES.md](PRACTICES.md) · [REVIEW.md](REVIEW.md) | Maintainer performance policy, P1–P15 hot-path rules & PR review standard |
| [Latest release (v0.4.33)](docs/releases/v0.4.33.md) · [Unreleased](docs/releases/unreleased.md) | Release notes & upcoming changelog |

---

## Contributing

We welcome contributors across four tracks — see **[CONTRIBUTING.md](CONTRIBUTING.md)** to get started, or join **[Discord](https://discord.gg/FVMcqbe4U)** (no PR required!):

1. **Language Plugins & AST Coverage:** Add or deepen tree-sitter extractors ([contributor-checklist.md](docs/contributor-checklist.md), [language-testing-guide.md](docs/language-testing-guide.md)).
2. **Correctness & Conformance:** Expand multi-language contracts and external conformance suites in [`rgctl/ckg-correctness`](https://github.com/rgctl/ckg-correctness).
3. **Security & Taint Rules:** Add declarative source/sink/sanitizer packs and threat-model rules ([Vulnerability & OSV Guide](https://rgctl.io/docs/guides/vulnerability-and-osv-analysis/)).
4. **Graph, CPG & Agent Tooling:** Optimize CSR projections, slicing, SESE clones, columnar storage, or IDE/agent skills ([analysis-architecture.md](docs/analysis-architecture.md)).

---

## License

MIT — see [LICENSE](LICENSE).
