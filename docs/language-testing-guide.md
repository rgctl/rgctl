# Language testing guide

Practical guide for contributors **adding or extending a programming language** in rgctl: where tests live, what new files to add, and what each suite must prove.

**Not this doc:** capability bar (Layers A–F) — see [tier-1-language-support.md](tier-1-language-support.md). Scaffold / crate layout — see that doc §3–4. PR workflow hub — [contributor-checklist.md](contributor-checklist.md).

---

## 1. Mental model

Language quality is proven at **four distances** from the plugin:

| Distance | Proves | Typical home |
|----------|--------|--------------|
| **Unit** | Grammar walkers emit the right symbols/relations for tiny snippets | `crates/rgctl-lang-{id}/` |
| **Fixture** | Structured query / CFG / taint on curated sources | `tests/fixtures/{id}/`, `tests/{id}_*.rs` |
| **Project** | Realistic multi-file graph + dashboard + expected-facts | `rgctl-tests/ecommerce-{id}/` |
| **Scale / QE** | Determinism, stable keys, invariants, cold discover | Shared QE binaries + Gate B corpus |

Always start with unit + a small fixture. Do not open a Tier 1 PR with only “discover succeeds on one file.”

**Tier-1 vs catalog (71-plugin × 17-dimension Correctness Matrix):** `rgctl` ships **71 active plugins** in `default_registry()` (`24` Tier-1 custom plugins with `*-ast-coverage.json` including `markdown`, `3` Mainframe custom line/card plugins `cobol`/`pli`/`jcl`, `39` Tier-2 `handler = "queries"` `tags.scm` plugins plus `3` standalone `rgctl-lang-{json,yaml,toml}` crates = `42` `tags.scm` crates, and `5` `rgctl-config-formats` plugins `yaml`/`json`/`toml`/`properties`/`xml`). New Tier-1 PRs must use single-pass `extract_all`, emit concrete byte spans (`start_byte`, `end_byte`, `name_rel_offset`), and keep the coverage JSON in sync (`RGCTL_AST_COVERAGE_STRICT=1` fails on drift; `RGCTL_AST_COVERAGE_TRACK=1` records dispatch hits in depth tests). Cross-language MRO (`Overrides`) and DI/route edges are part of the Tier-1 parity bar where the language has inheritance / frameworks.

> **Deprecation rule (`rgctl gql`):** `rgctl gql` is **deprecated**. Never write new correctness/QE/integration tests or migrate existing tests to execute `rgctl gql`. Always assert via canonical structured JSON verbs (`rgctl -f json find`, `callers`, `callees`, `relations`, `inventory`, `blast-radius`, `inspect`, `slice`, `cpg`, `security`, `clones`, `semantic`, `review`) or typed Rust snapshot APIs (`ColumnarGraphSnapshot`, `GraphView`, `AnalysisResults`).

---

## 2. Where to put tests (Yes / No placement policy)

Enforced mechanically in Tier-1 CI by `scripts/check-test-hygiene.py` (see issue #294):

- **YES — external consolidated crate/harnesses for black-box, cross-crate, conformance, and algorithm suites:**
  - `crates/rgctl-test-suite/tests/conformance/main.rs` — Tier-1/Tier-2/Mainframe in-process conformance, CFG, taint, and `expect-test` (`expect!` / `expect_file!`, `UPDATE_EXPECT=1 cargo test`) fixtures using `rgctl_test_suite::render_canonical_graph`.
  - `crates/rgctl-test-suite/tests/algorithms/main.rs` — graph & CPG algorithm audits (centrality, community, blast radius, dominance, slicing, taint, exports).
  - `crates/rgctl-test-suite/tests/metamorphic/main.rs` — 6-law metamorphic gate, determinism, stable-key invariance, snapshot diff invariance.
  - `tests/cli_contracts/main.rs` and `tests/scale_perf/main.rs` — root binary-dependent CLI/E2E/dashboard contracts (`CARGO_BIN_EXE_rgctl`) and Gate A/B perf suites. **Do not** add standalone `[[test]]` entries to root `Cargo.toml` (`autotests = false`).
- **NO — do NOT move private white-box unit tests into external `tests/`:**
  - Production `.rs` files follow a **0-LOC inline `#[cfg(test)]` policy**: keep production code clean by putting unit tests in `crates/<crate>/src/tests/<module>_tests.rs` wired via a 2-line `#[cfg(test)] #[path = "tests/<module>_tests.rs"] mod tests;`. This preserves private visibility with zero `pub` API leakage and zero extra linked binaries.

```text
crates/rgctl-lang-{id}/
  src/
    plugin.rs              # production code + 2-line #[cfg(test)] #[path = "tests/plugin_tests.rs"] mod tests;
    tests/plugin_tests.rs  # white-box unit tests (0 extra link binaries)
  {id}-ast-coverage.json   # grammar kind → extraction intent (build-gated)

crates/rgctl-test-suite/
  src/lib.rs               # shared extract_graph + render_canonical_graph + expect-test
  tests/
    conformance/main.rs    # single binary: all in-process language conformance/CFG/taint suites
    algorithms/main.rs     # single binary: graph & CPG algorithm audits
    metamorphic/main.rs    # single binary: metamorphic, determinism, stable-key suites

tests/
  cli_contracts/main.rs    # single binary: CLI/E2E/dashboard tests (CARGO_BIN_EXE_rgctl)
  scale_perf/main.rs       # single binary: Gate A/B cold_profile_gates & scale gates
  graph_correctness.rs     # 17-dimension ecommerce correctness runner
  fixtures/{id}/           # small sources for conformance / CFG / taint probes

rgctl-tests/ecommerce-{id}/
  src/…                    # multi-file sample app
  correctness/
    expected-facts.json    # graph_correctness harness (required for CI coverage)
```

Filter any consolidated harness by module or language name:

```bash
cargo test -p rgctl-test-suite --test conformance puppet
cargo test -p rgctl-test-suite --test algorithms centrality_audit
cargo test -p rgctl-test-suite --test metamorphic
cargo test --test cli_contracts subprocess_golden_path
cargo test --release --test scale_perf linux_cold_discover_within_baseline -- --ignored --nocapture
```

**Copy from a neighbor language** (same family helps):

| You’re adding… | Best templates |
|----------------|----------------|
| JVM-like (Kotlin, Groovy, Scala) | `java_*`, `ecommerce-java`, `java_langfeatures` |
| C-family | `c_*` / `cpp_*`, `ecommerce-c` / `ecommerce-cpp` |
| Dynamic (Ruby, PHP, JS) | `ruby_*` / `php_*` / `javascript_*` |
| Systems (Rust, Go) | `rust_*` / `go_*` |

---

## 3. What to add for a **new** language

Minimum set depends on tier. Checkboxes are “add these artifacts,” not “paste empty stubs.”

### Tier 3 (regex) — minimum

- [ ] Unit tests in `rgctl-lang-{id}` for pattern matches / non-matches
- [ ] Optional: one file under `tests/fixtures/{id}/` + a tiny integration test if discover wiring is non-obvious
- [ ] **No** CFG / taint / dashboard / Gate B requirements

### Tier 2 (generic tree-sitter) — minimum

- [ ] Plugin / config unit tests (`extract_symbols` on fixtures)
- [ ] `{id}-ast-coverage.json` + `ast_coverage` unit test (same drift rule as Tier 1)
- [ ] Optional fixture under `tests/fixtures/{id}/`
- [ ] CFG/taint/dashboard only if you claim those capabilities

### Tier 1 (custom plugin) — required test matrix

Add **all** of the following before calling the language “fully supported.” Ship incrementally if needed, but the PR that claims Tier 1 must close the gaps.

| # | Artifact | What it must prove |
|---|----------|--------------------|
| T1 | `cargo test -p rgctl-lang-{id}` | Symbols (functions/types), `Calls` (and inheritance if applicable), honesty limits documented in tests or plugin comments |
| T2 | AST coverage JSON + unit test | Every named grammar kind classified; bump grammar ⇒ update JSON |
| T3 | `tests/fixtures/{id}/langfeatures/` (+ optional) | Snippets for features you claim (methods, generics, embeds, …) |
| T4 | `tests/{id}_langfeatures.rs` + `[[test]]` | After `discover -l {id}`, structured queries (`find`, `callers`, `relations`) find harness symbols and expected `Calls` |
| T5 | `tests/{id}_cfg_analysis.rs` | `discover --with-cfg`: CFG block/edge counts or kinds for a branching + looping function |
| T6 | `crates/rgctl-test-suite/tests/conformance/{id}_taint.rs` + `rules/taint/{id}.yaml` | At least one source→sink path (or pack hit) with `--with-cfg --with-taint` |
| T7 | `rgctl-tests/ecommerce-{id}/` | Multi-file sample with real calls across files |
| T8 | `…/correctness/expected-facts.json` | Registered in `tests/graph_correctness.rs` `PROJECTS`; `min_functions` / `min_calls_edges` (prefer exact harness symbols when stable) |
| T9 | `tests/cli_contracts/dashboard_ecommerce_{id}.rs` | Release discover with dashboard harness flags; CFG index available |
| T10 | Field-write / Layer F golden (if CPG claimed) | `{id}_cfg_captures_field_write_and_query` pattern in `crates/rgctl-analysis/src/tests/field_write_tests.rs` — see Tier 1 Layer F |
| T11 | Gate B cold discover (scale) | ~10k-file corpus entry in [AGENTS.md](../AGENTS.md) Gate B table + baseline in `tests/scale_perf/cold_profile_gates.rs` once numbers exist |

**Shared graph QE (no new binary required, but your fixtures must pass):**

| Suite | Command | Your language is covered when… |
|-------|---------|--------------------------------|
| 17-Dimension Graph Correctness + `INV-1..INV-9` | `cargo test --test graph_correctness` | Registered in `tests/graph_correctness.rs` (`rgctl-tests/ecommerce-{id}` or `tests/fixtures/correctness_matrix/{id}`) with `expected-facts.json` v2 (covers all 24 Tier-1 languages; runs in isolated `TempDir` sandboxes) |
| Fast 6-Law In-Process Metamorphic Gate | `cargo test -p rgctl-test-suite --test metamorphic metamorphic_correctness_qe` | Listed in all 24 Tier-1 snippets (verifies Law 1 Mode Monotonicity, Law 2 Sibling Edit Isolation, Law 3 Cold vs Incremental `IncrementalUpdater` Equivalence, Law 4 Lazy vs `--with-cfg` CPG Equivalence across 22 CFG languages, Law 5 `diff_snapshots` Semantic Classification, Law 6 `content_digest` Bitwise Determinism, + multi-repo `merge`) |
| Lossless Writeback Round-Trip | `cargo test --test cli_contracts writeback_roundtrip_tier1` | Listed in all 24 Tier-1 plugins (verifies Red-Green `NodeRow` spans, trivia preservation, and surgical identifier rename) |
| Stable-Key Line-Shift | `cargo test -p rgctl-test-suite --test metamorphic stable_key_invariance_qe` | Listed in all 24 Tier-1 languages in `LANGS` (prepend 15 comments/blanks → `diff_snapshots` adds/removes **0** nodes/edges; **do not** put line numbers in `qualified_name`) |
| 20-Language Taint & Sanitizer Matrix | `cargo test -p rgctl-test-suite --test algorithms taint_analysis` | Covered in `taint_tier1_all_20_languages_intra_inter_and_sanitizer` (intra-procedural taint, dominating sanitizer suppression, and inter-procedural `InterproceduralSlicer` flow) |
| 16-Language OOP/Trait MRO & Dispatch | `cargo test --test cli_contracts cross_language_mro_and_di` | Covered in `all_16_oop_trait_languages_mro_overrides_inherited_dispatch_and_unqualified_calls` (`Extends`/`Implements`/`Overrides`, inherited call dispatch, and unqualified intra-class calls) |
| Mainframe Triad (`cobol`, `pli`, `jcl`) | `cargo test -p rgctl-test-suite --test conformance mainframe_plugins_correctness` | Paragraphs/procedures/job steps, COBOL `PROCEDURE DIVISION` `<entry>` callable linking, JCL `PEND` scoping, `DD DSN=` dataset `References`, + `INV-1..INV-9` |
| Tier-2 `tags.scm` (42) + Config Formats (5) | `cargo test -p rgctl-test-suite --test conformance tier2_query_plugins_correctness` | All 39 `default_registry()` + 3 standalone `QueryLanguagePlugin` crates, `.m` ObjC/MATLAB disambiguation, all 5 `ConfigFormatPlugin`s (`UsesConfig`), concrete byte spans, + `INV-1..INV-9` |
| Extraction determinism | `cargo test -p rgctl-test-suite --test metamorphic graph_determinism_qe` | Multi-file fixture; counts and `content_digest` stable across file order / thread count |
| Cross-feature QE | `cargo test --test cli_contracts cross_feature_qe` | Collision / CALLS↔blast↔CFG agreement on shared fixtures |

---

## 4. What to assert (by suite)

### Plugin unit tests (`rgctl-lang-{id}`)

Assert on **extracted structures**, not CLI:

- Function/method **name**, **file**, **start_line** (line may move; identity must not depend on line — use `qualified_name` without `@L{n}`)
- At least one **`Calls`** edge between in-fixture symbols
- Inheritance / implements edges if the language has them
- Negative: do not invent calls into string literals / comments

### `{id}_langfeatures.rs`

Typical pattern (see `tests/ruby_langfeatures.rs`, `tests/go_langfeatures.rs`):

1. Cold `discover . -l {id}` on `rgctl-tests/ecommerce-{id}` or `tests/fixtures/{id}/langfeatures`
2. `rgctl -f json find` / `callers` / `callees` / `relations` / `inventory` (**never** `rgctl gql` — `gql` is deprecated; all new and migrated tests must use structured JSON verbs or typed Rust snapshot APIs)
3. Assert symbol presence, callee/caller sets, and language property when set

### `{id}_cfg_analysis.rs`

- Discover with `--with-cfg` (and `-l {id}`)
- Inspect CFG via CLI (`inspect` / dashboard index / analysis APIs used by sibling tests)
- Require branching (`if`) and a loop when the language has them
- Prefer exact block/edge counts on a frozen harness function

### `{id}_taint.rs`

- Declarative pack under `crates/rgctl-analysis/rules/taint/{id}.yaml` (preferred over hard-coded Rust detectors)
- Fixture with a clear source and sink
- Assert a finding path exists (JSON schema + non-empty path)

### `expected-facts.json` (`graph_correctness`)

Schema: [rgctl-tests/correctness/SCHEMA.md](../rgctl-tests/correctness/SCHEMA.md). Policy: [QE.md](../rgctl-tests/correctness/QE.md) (required failures stay red).

| Field | Guidance |
|-------|----------|
| `graph.min_functions` / `min_calls_edges` | Floor so empty extract fails CI |
| `graph.exact_*` / `forbidden_edges` | Use when the harness is stable |
| `symbols.*.exact_callees` / `exact_callers` | Prefer over soft mins for correctness harness methods |
| `symbols.*.identity.canonical_fqn` | Must match what blast/inspect emit **today** |
| `invariants.B*` | Enable B1/B2/B5… only when CFG/blast are wired for the language |

After discover, `graph_correctness` (along with the metamorphic, mainframe, and Tier-2 suites) runs **`assert_graph_invariants` (`INV-1`..`INV-9`)**: sorted unique nodes/edges (`INV-1`/`INV-2`), `Calls`/inheritance/`Contains` endpoint legality (`INV-3`), `StableNodeKey` consistency (`INV-4`), CSR/reverse-index bijection (`INV-5`), deterministic `content_digest` (`INV-6`), external-stub isolation (`INV-7`), byte-span & proper container inequality (`INV-8`: `0 <= start_byte <= end_byte <= file_byte_len`, reconstructed identifier span inside declaration span, and `(member.start_byte, member.end_byte) != (container.start_byte, container.end_byte)` while permitting out-of-line Go/Rust/C++/Ruby/C# methods), and sibling source-written `Function` span distinctness (`INV-9`, exempting synthetic/Lombok/macro-generated nodes). Always fail closed: if an invariant fails, fix the extractor or graph builder — never weaken or skip the invariant.

### Dashboard ecommerce

- Follow `tests/dashboard_harness.rs` + an existing `dashboard_ecommerce_*.rs`
- Release binary; assert discover metrics and CFG/taint index availability as siblings do

### Stable keys (mandatory for Tier 1)

`StableNodeKey` facets are **path + name + node_type + qualified_name** — **not** `start_line`.

- Prepending blank/comment lines must not add/remove nodes or edges in `diff_snapshots`
- If your plugin puts `@L{line}` (or similar) in `qualified_name`, line-shift QE will fail — fix the plugin

### Cold / Gate B

- Small fixtures never replace Gate B
- When ready: fetch corpus (`./scripts/fetch-profile-repos.sh`), record `wall_secs` / nodes from `[profile] discover summary`, add ignored gate + baseline (+10%) in `tests/scale_perf/cold_profile_gates.rs`
- Document corpus path and env override in [AGENTS.md](../AGENTS.md) Gate B table

---

## 5. Wiring a new conformance or CLI test module

Do **not** add new top-level `[[test]]` entries to root `Cargo.toml` (`scripts/check-test-hygiene.py` rejects them):

1. For in-process language conformance / CFG / taint tests (preferred), add a submodule under `crates/rgctl-test-suite/tests/conformance/{name}.rs` and register `mod {name};` in `crates/rgctl-test-suite/tests/conformance/main.rs` (use `rgctl_test_suite::render_canonical_graph` + `expect!` for concise snapshot assertions).
2. For CLI-binary tests (`CARGO_BIN_EXE_rgctl`), add a submodule under `tests/cli_contracts/{name}.rs` and register `mod {name};` in `tests/cli_contracts/main.rs`.
3. Run with a module filter:

```bash
cargo test -p rgctl-test-suite --test conformance {name} -- --nocapture
# or for CLI binary tests:
cargo test --test cli_contracts {name} -- --nocapture
```

---

## 6. Commands to run before a language PR

Replace `{id}` with your language id (`ruby`, `kotlin`, …).

```bash
# Format / lint / test-hygiene (touched crates + policy)
./scripts/preflight-pr.sh --quick

# AST coverage drift (single-pass KindDispatchTable manifests)
RGCTL_AST_COVERAGE_STRICT=1 cargo check -p rgctl-languages
# optional runtime hit tracking:
# RGCTL_AST_COVERAGE_TRACK=1 cargo test -p rgctl-lang-{id} --test {id}_depth_extraction

# Plugin units
cargo test -p rgctl-lang-{id}

# Consolidated language conformance / CFG / taint
cargo test -p rgctl-test-suite --test conformance {id} -- --nocapture

# Graph correctness (includes your ecommerce-{id} once registered)
cargo test --test graph_correctness -- --nocapture

# Shared QE (metamorphic + stable keys + determinism)
cargo test -p rgctl-test-suite --test metamorphic -- --nocapture

# Dashboard (release)
cargo build --release --bin rgctl
cargo test --release --test cli_contracts dashboard_ecommerce_{id}:: -- --nocapture

# Full contributor workflow (when ready)
# see contributor-checklist.md §5
```

Paste the commands you ran in the PR description.

---

## 7. Checklist (copy into PR)

```markdown
### Language testing ({id})

- [ ] Tier chosen (1 / 2 / 3) and honesty limits noted
- [ ] `rgctl-lang-{id}` unit tests green
- [ ] AST coverage JSON updated / registered
- [ ] `tests/{id}_langfeatures.rs` (Tier 1)
- [ ] `tests/{id}_cfg_analysis.rs` (Tier 1)
- [ ] `tests/{id}_taint.rs` + `rules/taint/{id}.yaml` (Tier 1)
- [ ] `rgctl-tests/ecommerce-{id}/` + `correctness/expected-facts.json`
- [ ] `PROJECTS` entry in `tests/graph_correctness.rs`
- [ ] `dashboard_ecommerce_{id}` (Tier 1)
- [ ] Listed in `stable_key_invariance_qe` `LANGS` (no line-coupled QN)
- [ ] Gate B corpus planned or baselined (Tier 1 scale)
- [ ] Docs: languages coverage page regenerates from JSON; checklist / this guide updated if you invent a new suite pattern
```

---

## 8. Related docs

| Doc | Role |
|-----|------|
| [tier-1-language-support.md](tier-1-language-support.md) | Capability Layers A–F + scaffold steps |
| [contributor-checklist.md](contributor-checklist.md) | End-to-end PR hub |
| [languages/README.md](languages/README.md) | AST coverage SSOT / website |
| [rgctl-tests/correctness/SCHEMA.md](../rgctl-tests/correctness/SCHEMA.md) | `expected-facts.json` fields |
| [rgctl-tests/correctness/QE.md](../rgctl-tests/correctness/QE.md) | Required-red policy |
| [AGENTS.md](../AGENTS.md) | Gate A/B cold profiles, ingest rules |
| [internal/integration-tests.md](internal/integration-tests.md) | Broader Tier A/B/C integration matrix |
