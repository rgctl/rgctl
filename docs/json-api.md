# rgctl JSON API

Programmatic reference for parsing rgctl output. Every structured CLI command emits **one JSON document on stdout** when invoked with `-f json` / `--format json`.

**Canonical JSON reference** (includes field catalogs formerly in `cli-output-schemas.md`).

**Source of truth (Rust types):** `crates/rgctl-service` JSON modules (CLI `src/cli/*_output.rs` re-exports).

---

## Table of contents

1. [Invocation](#1-invocation)
2. [Schema versioning](#2-schema-versioning)
3. [Command index](#3-command-index)
4. [`discover`](#4-discover)
5. [Structured query verbs](#5-structured-query-verbs)
6. [`blast-radius`](#6-blast-radius)
7. [`metrics`](#7-metrics)
8. [`check`](#8-check)
9. [`slice`](#9-slice)
10. [`inspect`](#10-inspect)
11. [`export` (file formats)](#11-export-file-formats)
12. [On-disk JSON after `discover`](#12-on-disk-json-after-discover)
13. [Exit codes](#13-exit-codes)
14. [Parsing recipes](#14-parsing-recipes)
15. [`semantic`](#15-semantic)
16. [`communities`](#16-communities)
17. [`cpg`](#17-cpg)
18. [`vuln triage` / `deps check` / `vuln analyze` / `taint`](#18-vuln-triage--deps-check--vuln-analyze--taint)
19. [`install`](#19-install)
20. [`writeback` (`verify` / `export` / `patch`)](#20-writeback-verify--export--patch)
21. [`diff`](#21-diff)
22. [`dead-code`](#22-dead-code)

---

## 1. Invocation

### Global flags

| Flag | Effect |
|------|--------|
| `-f json` | Emit structured JSON on **stdout** |
| `-r PATH` | Repository root (default: cwd) |
| `-o FILE` | Write stdout payload to a file instead of the terminal |

```bash
export REPO=/path/to/coolstore
rgctl -r "$REPO" -f json find --type function --limit 5 | jq .
rgctl -r "$REPO" -f json blast-radius ShoppingCartService -o /tmp/blast.json
```

### Stdout vs stderr

| Mode | stdout | stderr |
|------|--------|--------|
| `-f json discover` | Single JSON telemetry object | Quiet (errors only) unless `-v` |
| `-f json` (other commands) | Single JSON result | Errors / warnings |
| Default text | Human-readable tables | Progress / info logs |

**Rule:** parse **stdout only** for JSON. Do not scrape stderr.

### Prerequisites

All query commands require a prior successful `discover` (creates `.rgctl/graph.snapshot.bin` and related caches). See [user-guide.md](user-guide.md).

---

## 2. Schema versioning

Every JSON payload includes a top-level **`schema_version`** integer. Check it before parsing nested fields.

```javascript
const doc = JSON.parse(stdout);
if (doc.schema_version !== 2) {
  throw new Error(`unsupported blast-radius schema ${doc.schema_version}`);
}
```

| Command | Current `schema_version` | Breaking changes |
|---------|------------------------:|------------------|
| `discover` | **2** | v2 introduced structured `metrics` block |
| `blast-radius` | **2** | v2 added `target.language`, `target.canonical_fqn`, `metrics.caller_depth_limit` |
| `find` / `callers` / `callees` / `relations` / `inventory` | **2** | Structured-query envelope |
| `status` | **3** | v3 adds `capabilities` (structural / cfg_cpg / semantic / agent_skills unlock hints) |
| `update` | **1** | Incremental structural patch |
| `metrics` | **1** | — |
| `check` | **1** | — |
| `slice` | **1** | — |
| `inspect` | **1** | — |
| `semantic index` | **2** | CLI index telemetry |
| `semantic query` | **3** | hits + optional expansion / fusion fields |
| `semantic distill` | **1** | RBVK matrix write (hash/code-daemon teacher) |
| `communities` | **1** | list / label |
| `clones` | **1 / 2** | exact Type-1 / bloom (v1); fragment hammocks (v2) + optional seed |
| `cpg` (status / mutations / flows / …) | **1** | per-subcommand shapes |
| `vuln` / `deps` | **1** | OSV triage / deps check / analyze |
| `diff` | **1** | Cold/open columnar snapshot pair diff (`DiffResponse`) |
| `install` | **3** | agent pack write report (`list-agents` JSON is separate; see §19) |
| `writeback` (`verify` / `export` / `patch`) | *(TrustLedgerReport)* | `files_processed`, `files_verified_identical`, `bytes_written`, `edits_applied`, `entries[]` |

**Omitted vs null:** optional fields are **absent** when unset (not `null`), unless noted otherwise. Empty collections are usually `[]`, not omitted.

**Graph topology reuse:** `slice` (text view) and `inspect` (cfg/pdg) share node/edge shapes documented in the field catalogs below (§ Field catalogs / inspect & slice).

---

## 3. Command index

| Command | `-f json` | Primary keys | Typical use |
|---------|:---------:|--------------|-------------|
| `discover` | ✅ | `metrics` | CI ingestion gates, timing |
| `find` / `callers` / `callees` / `relations` / `inventory` | ✅ | `entities`, `edges`, `counts` | Symbol lookup, call graph, inventories |
| `status` | ✅ | `status`, `nodes`, `edges`, `index_current` | Session snapshot + source staleness |
| `update` | ✅ | `files_affected`, node/edge deltas | Incremental structural graph patch |
| `blast-radius` | ✅ | `target`, `metrics`, `topology` | Change-impact automation |
| `metrics` | ✅ | `pagerank`, `betweenness`, `communities` | Hotspot ranking |
| `check` | ✅ | `passed`, `violations` | CI policy gate |
| `slice` | ✅ | `lines` / `nodes` / `edges` / `taint` | Line-level analysis |
| `inspect` | ✅ | `layer`, `nodes`, `edges` | CFG/PDG/dominance dumps |
| `semantic` | ✅ | `hits` / `functions_indexed` | Opt-in NL / keyword search |
| `communities` | ✅ | `communities`, `modularity` | Named community labels |
| `clones` | ✅ | `groups`, `graph_digest` | Exact / bloom / fragment (SESE + 1-WL) clone groups; not semantic search |
| `review check` / `review paths` / `review export` | ✅ | violations / paths / composed export | Temporal PR gate + call-path deltas (`pr-check` = alias) |
| `dead-code` | ✅ | `summary`, `findings` | Graph-reachability dead-code detection |
| `cpg` | ✅ | varies by subcommand | Hybrid CPG façade (`slice` / `inspect` are canonical for flow/CFG) |
| `vuln` / `deps` | ✅ | varies | OSV triage / analyze / deps check (`security …` aliases same handlers) |
| `security` | ✅ | same as `vuln`/`deps`/`taint` | Soft namespace; no separate JSON schema |
| `writeback` | ✅ | `files_processed`, `entries` | Lossless round-trip verify, export, and piece-table patch (`TrustLedgerReport`) |
| `diff` | ✅ | `digest_equal`, `nodes_added`, `timings` | Columnar snapshot pair comparison |
| `install` | ✅ | `writes` | Install bundled agent pack (skills + optional commands) |
| `export` | ❌ (file) | — | Full-graph serialization |
| `serve` | ❌ | — | HTTP dashboard + semantic API (foreground) |

Help groups commands as Lifecycle · Query · Analysis · Security · Policy · Meta (`rgctl --help` command map).

---

## 4. `discover`

```bash
rgctl -f json discover PATH [-l LANGS] [-e PATTERNS] [--with-cfg] [--with-taint] \
  [--with-git] [--git-since 90.days] [--scip PATH.scip] [--full]
```

### TypeScript shape

```typescript
interface DiscoverResponse {
  schema_version: 2;
  command: "discover";
  metrics: {
    files_discovered: number;
    files_indexed: number;
    files_skipped: number;
    nodes_generated: number;
    edges_generated: number;
    duration_ms: number;
  };
  full?: true;
  plan?: { id: "basic_discover" | "deep_pass" | "semantic_index"; status: string }[];
}
```

With `--full`, stdout is still **one** JSON object (`full: true` + `plan`). Live stage updates go to `.rgctl/pipeline_status.json` (`schema_version` 1, `command: "pipeline_status"`). `GET /api/status` on HTTP `serve` returns the same document.

### Example

```json
{
  "schema_version": 2,
  "command": "discover",
  "metrics": {
    "files_discovered": 120,
    "files_indexed": 118,
    "files_skipped": 2,
    "nodes_generated": 1842,
    "edges_generated": 4103,
    "duration_ms": 12500
  }
}
```

### jq

```bash
rgctl -f json discover . | jq '.metrics | {nodes: .nodes_generated, ms: .duration_ms}'
```

---

## 5. Structured query verbs

Agent-facing graph exploration: `find`, `callers`, `callees`, `relations`, `inventory`, and `status`. Guide: [Structured Query](https://rgctl.io/docs/guides/structured-query/).

**Source:** `crates/rgctl-graph/src/structured_query.rs`, `src/cli/structured_query.rs`, `src/cli/session_status.rs`

### `find`

```bash
rgctl -f json find [PATTERN] [--type TYPE] [--file GLOB] [--scope PREFIX] \
  [--annotation NAME] [--show-attributes] [--package COORD] [--exact] [--limit N] [--count-only]
```

```typescript
interface FindResult {
  schema_version: 2;
  returned: number;
  total: number;
  entities?: EntityRow[];
}

interface EntityRow {
  id: string;
  name: string;
  type: string;              // lowercase CLI form, e.g. "function"
  qualified_name?: string;
  file?: string;
  line?: number;
  attributes?: string;       // with --show-attributes + --annotation
}
```

Ambiguous symbols return `error: "ambiguous_symbol"` with `candidates[]` (stdout JSON, exit non-zero).

### `callers` / `callees`

```bash
rgctl -f json callers SYMBOL [--depth N] [--file GLOB] [--limit N]
rgctl -f json callees SYMBOL [--depth N]
```

```typescript
interface CallNeighborsResult {
  schema_version: 2;
  target: EntityRow;
  callers?: EntityRow[];     // `callers` subcommand
  callees?: EntityRow[];     // `callees` subcommand
  hops: number[];
  returned: number;
  total: number;
  depth: number;
  direction: "callers" | "callees";
}
```

### `relations`

```bash
rgctl -f json relations [SYMBOL] --edge EDGE [--direction out|in|both] [--from-type T] [--to-type T] [--depth N]
```

```typescript
interface RelationsResult {
  schema_version: 2;
  target?: EntityRow;
  edges: EdgeRow[];
  returned: number;
  total: number;
}

interface EdgeRow {
  source: EntityRow;
  edge: string;
  direction: string;
  target: EntityRow;
  hops?: number;
  /** Distinct `(source,target,edge)` rows after aggregation. Columnar snapshots
   *  collapse identical edges on write (INV-2), so on-disk `occurrences` is `1`
   *  per distinct triple; in-memory backends may still report multiplicity. */
  occurrences: number;
}
```

### `inventory`

```bash
rgctl -f json inventory --by type|edge|lang|file|community|import-prefix [--prefix STR] [--file GLOB] [--scope PREFIX]
```

```typescript
interface InventoryResult {
  schema_version: 2;
  by: string;
  counts: { key: string; count: number; occurrences?: number }[];
}
```

### `status`

```bash
rgctl -f json status
```

```typescript
interface SessionStatus {
  schema_version: 3;
  command: "status";
  status: "ok" | "missing";
  repo: string;
  snapshot?: string;
  digest?: string;
  nodes?: number;
  edges?: number;
  /** Present when status is `ok`: sources match file_hashes.json */
  index_current?: boolean;
  dirty_files?: number;
  files_added?: number;
  files_changed?: number;
  files_deleted?: number;
  dirty_sample?: string[];
  /** Live `serve --watch` elected via `.rgctl/watch.lock` */
  watcher_alive?: boolean;
  watcher_pid?: number;
  /** Pending lines in `.rgctl/update_queue.jsonl` */
  update_queue_pending?: number;
  /** Unlock hints for structural graph / CFG-CPG / semantic / agent skills */
  capabilities?: {
    structural_graph?: { ready: boolean; path?: string; unlock_command?: string };
    cfg_cpg?: { ready: boolean; path?: string; unlock_command?: string; cpg_overlay?: boolean; ast_skeleton?: boolean };
    semantic_index?: { ready: boolean; unlock_command?: string };
    agent_skills?: { installed_hosts: string[]; unlock_command?: string };
  };
  message?: string;
}
```

When `index_current` is `false`, `message` hints at `rgctl update` or `serve --watch`. Status does not rewrite the snapshot.

### `update`

```bash
rgctl -f json update
rgctl -f json update --files src/Foo.java
rgctl -f json update --since HEAD~1
rgctl -f json update --no-wait          # enqueue only when serve --watch is live
rgctl -f json update --wait-timeout 30
```

```typescript
interface UpdateResultJson {
  schema_version: 1;
  command: "update";
  files_added: number;
  files_changed: number;
  files_deleted: number;
  files_affected: number;
  nodes_added: number;
  nodes_removed: number;
  edges_added: number;
  edges_removed: number;
  duration_ms: number;
  message?: string; // e.g. "already current"
  /** Present when completed via the watch queue */
  source?: "watch_queue";
  warnings?: string[];
}

/** `--no-wait` while a live watcher holds the lock */
interface UpdateQueuedJson {
  schema_version: 1;
  command: "update";
  queued: true;
  request_id: string;
  message?: string;
}
```

When `serve --watch` is live, `update` enqueues to `.rgctl/update_queue.jsonl` and waits for a result (default). See [Watch mode](https://rgctl.io/docs/guides/watch-mode/).

### jq examples

```bash
rgctl -f json find --type function --count-only | jq '.total'
rgctl -f json find clearCart --type function --exact | jq '.entities[].file'
rgctl -f json callers clearCart | jq '.callers[].name'
rgctl -f json relations clearCart --edge calls --direction in | jq '.edges[].source.name'
rgctl -f json inventory --by community | jq '.counts[:5]'
rgctl -f json communities list | jq '.communities[:5]'
```

---

## 6. `blast-radius`

```bash
rgctl -f json blast-radius SYMBOL [--depth N] [--policy-file PATH] [--with-slices]
```

### TypeScript shape

```typescript
interface BlastRadiusResponse {
  schema_version: 2;
  target: {
    id: string;              // UUID
    symbol: string;
    class_context: string | null;
    file_path: string;
    language: string;        // "java" | "rust" | "python" | "unknown"
    signature?: string;      // omitted when unknown
    canonical_fqn: string;   // prefer for routing: "Class::method"
  };
  metrics: {
    score: number;           // 0–100
    direct_callers_count: number;
    impact_zone_size: number;
    caller_depth_limit?: number;  // present when --depth N
  };
  topology: {
    scc_component_id: number | null;
    direct_callers: SymbolContext[];
    impact_zone: SymbolContext[];
  };
  gatekeeping: {
    policy_status: "SKIPPED" | "PASS" | "VIOLATED";
    violations: PolicyViolation[];
    handoffs: SliceHandoff[];  // [] unless --with-slices
  };
}

interface SymbolContext {
  id: string;       // UUID — stable join key
  fqn: string;      // display name (language-native)
  file_path: string;
}

interface SliceHandoff {
  callee: string;
  param: string;
  index: number;
}
```

### Policy violations (`gatekeeping.violations`)

Tagged union — discriminant field is **`kind`**:

| `kind` | Fields |
|--------|--------|
| `domain_isolation` | `source_domain`, `reached_domain`, `node` |
| `scale_failure` | `count`, `max` |
| `cascade_hazard` | `node`, `betweenness`, `threshold` |
| `sanitization_bypass` | `sink_line`, `path_trace`, `sanitizer_node` |

### jq

```bash
# Impact score and caller UUIDs
rgctl -f json blast-radius ShoppingCartService \
  | jq '{score: .metrics.score, callers: [.topology.direct_callers[].id]}'

# Depth-capped impact zone
rgctl -f json blast-radius CartEndpoint --depth 3 \
  | jq '.metrics.caller_depth_limit, .topology.impact_zone | length'

# Policy gate
rgctl -f json blast-radius OrderService --policy-file policy.json \
  | jq '.gatekeeping.policy_status, .gatekeeping.violations'
```

**Routing rule:** use `target.canonical_fqn` and `topology.*.id` (UUID). Treat `topology.*.fqn` as display text only.

### Migration from legacy flat JSON

Older rgctl emitted a flat object (`symbol`, `score`, `direct_callers[]`, `impact_zone[]` at the root). Current output is **nested** with `schema_version: 2`. See the blast-radius field catalog in this document for the full table and jq path mapping.

```bash
# Was: jq '.score'  →  Now:
jq '.metrics.score'

# Was: jq '.direct_callers[]'  →  Now:
jq '.topology.direct_callers[].fqn'

# Prefer for automation (v2):
jq '.target.canonical_fqn'
```

---

## 7. `metrics`

```bash
rgctl -f json metrics [--pagerank] [--betweenness] [--communities] [--churn] \
  [--iterations N] [--include-tests]
```

Default (no section flags) includes PageRank, betweenness, and communities. `--churn` (or default when `.rgctl/analysis/git_churn.json` exists after `discover --with-git`) adds `churn_hotspots`. Requesting a single flag omits the others entirely. Default PageRank tops filter by `NodeRole` (production); `--include-tests` includes test nodes.

### TypeScript shape

```typescript
interface MetricsResponse {
  schema_version: 1;
  pagerank?: {
    top: { node: string; pagerank: number }[];  // max 20
    converged: boolean;
    iterations: number;
    max_delta: number;
  };
  betweenness?: { node: string; score: number }[];  // max 20, top-level array
  communities?: {
    count: number;
    modularity: number;
    assignments: number;
  };
  churn_hotspots?: Array<{
    node: string;
    kind: "file" | "function";
    name: string;
    file_path?: string;
    hotspot_score: number;
    commit_count?: number;
    churn_lines?: number;
    recency_churn_score?: number;
    co_changing_files?: Array<{ file_path: string; cochange_count: number; jaccard: string }>;
  }>;
}
```

### jq

```bash
rgctl -f json metrics --pagerank | jq '.pagerank.top[:5]'
rgctl -f json metrics | jq '.communities.modularity'
rgctl -f json metrics --churn | jq '.churn_hotspots[:5]'
```

---

## 8. `check`

```bash
rgctl -f json check --policy-file policy.json
rgctl -f json check --policy-file policy.json \
  --base-ref origin/main --head-ref HEAD --strict
```

Evaluates policy rules against **git-scoped** functions. Default scope: `git diff --name-only HEAD` (working tree vs last commit). With `--base-ref` and `--head-ref`: commit-to-commit diff. Without `--strict`, empty scope falls back to all functions.

### TypeScript shape

```typescript
interface CheckResponse {
  schema_version: 1;
  policy: string;           // path passed to --policy-file
  passed: boolean;
  violations: {
    symbol: string;
    error?: string;         // engine error (mutually exclusive with violation)
    violation?: string;     // human-readable policy text
  }[];
}
```

### jq

```bash
rgctl -f json check --policy-file policy.json | jq '{passed, count: (.violations | length)}'
```

---

## 8b. `review check` / `pr-check`

```bash
rgctl -f json review check --policy-file rgctl-tests/rgctl-pr-policy.json \
  --base-ref origin/main --head-ref HEAD --strict
# Compatibility alias (identical JSON + exit codes):
rgctl -f json pr-check --policy-file rgctl-tests/rgctl-pr-policy.json \
  --base-ref origin/main --head-ref HEAD --strict
```

Temporal PR gate: compares base + head graph snapshots, git-scoped entities, classifies violations as `new` | `existing` | `resolved` | `regression`. Default head synthesis builds a delta head from the base artifact; use `--full-snapshots` for pre-built dual artifacts. Flags: `--bisect`, `--synthetic-head worktree`, `--cascade-depth`. Preferred command name is **`review check`**; `pr-check` remains a synonym. Guide: [Pr Review](https://rgctl.io/docs/guides/pr-review/).

---

## 8c. `review paths`

```bash
rgctl -f json review paths --base-ref origin/main --head-ref HEAD --full-snapshots
# Optional: --upstream-depth 2 --downstream-depth 1 --symbol submitOrder --fanout 10 --max-symbols 50
```

Structural before/after call-path report (not a policy gate). Shares base/head artifact prep with `review check`. Truncation sets flags in JSON but still exits **0** when the report is produced. Ambiguous `--symbol` returns `ambiguous` candidates and exits **2**. Guide: [Pr Review](https://rgctl.io/docs/guides/pr-review/).

### TypeScript shape

```typescript
interface ReviewPathsResponse {
  schema_version: 1;
  command: "review paths";
  change_summary: {
    changed_symbols: number;
    call_edges: {
      added: number;
      removed: number;
      retargeted: number;
      unchanged: number;
    };
    files_in_scope: number;
    unscored_files: number;
  };
  truncation: { symbols: boolean; fanout: boolean; depth: boolean };
  symbols: {
    stable_key: string;
    name: string;
    kind: string;
    base?: { file?: string; start_line: number; end_line: number };
    head?: { file?: string; start_line: number; end_line: number };
    path_before: string[];
    path_after: string[];
    path_delta: PathDelta[];
    truncation: { symbols: boolean; fanout: boolean; depth: boolean };
  }[];
  unscored_files: { path: string; reason: string }[];
  ambiguous: { name: string; file?: string; stable_key: string }[];
}

type PathDelta =
  | { kind: "added"; from: string; to: string; call_site_line?: number }
  | { kind: "removed"; from: string; to: string; call_site_line?: number }
  | { kind: "retargeted"; from: string; to_before: string; to_after: string };
```

### TypeScript shape

```typescript
interface PrCheckResponse {
  schema_version: "2";
  passed: boolean;
  violations: {
    symbol: string;
    classification: "new" | "existing" | "resolved" | "regression";
    violation: PolicyViolation;  // tagged union — see check / blast-radius
    stable_key: number;
    introduced_in_commit?: string;  // with --bisect
    severity?: "warn" | "fail";   // calendar grace / sunset
  }[];
  violations_summary: {
    new: number;
    existing: number;
    resolved: number;
    regression: number;
  };
  graph_diff: {
    nodes_added: number;
    nodes_removed: number;
    nodes_changed: number;
    edges_added: number;
    edges_removed: number;
  };
  scope: { files: number; entities: number };
}
```

Exit **1** when `passed` is false. With `scope.new_violations_only`, only `new` (and `regression` when `scope.fail_on_regression` is true) block the gate. `resolved` violations are reported as debt paid down and do not fail.

Appends outcomes to `.rgctl/violation_ledger.jsonl` keyed by `(stable_key, rule_id)`.

---

## 8d. `review export`

```bash
# Writes {repo}/.rgctl/workflows/review.json
rgctl review export --base-ref origin/main --head-ref HEAD --full-snapshots

# One document on stdout, for piping
rgctl review export --stdout | jq .review_paths.change_summary
```

Composes `review paths`, an optional `review check`, and the violation timeline into **one versioned
artifact**, so a consumer needs a single fetch instead of orchestrating three commands. It **composes
and does not recompute** — each section is produced by the same builder or the same evaluation path as the
corresponding command, so the two cannot drift apart in what they compute.

Two deliberate differences, both so that exporting does not mutate what it reports on: `policy` is
evaluated against the on-disk ledger for classification but **without appending** to it, and `--bisect` is
skipped. So "identical output" is not the claim; "same evaluation, modulo read-only and no bisect" is.

**`provenance.commands` are a starting point, not a re-run recipe.** Each entry names the command behind a
section and the refs it used, but not every flag the evaluation applied — `full_snapshots`, `bisect`,
`cascade_depth` and `strict` are fixed values at the evaluation site rather than the flags the export was
invoked with. A consumer that wants to reproduce a section should read what it needs from the schema rather
than treating the string as executable.

**Read-only.** Unlike `review check`, `review export` does **not** append to
`.rgctl/violation_ledger.jsonl`. The policy section is evaluated against an in-memory ledger, so
exporting never mutates the state it reports on and repeated exports stay identical.

Precedence for the output target: `-o PATH` → `--stdout` → `{repo}/.rgctl/workflows/review.json`.

### TypeScript shape

```typescript
interface ReviewExportEnvelope {
  schema_version: "1";
  command: "review export";
  /** Unix seconds. The only field that differs between two exports over the same inputs. */
  generated_at: string;
  /** Same shape as `review paths` (its own schema_version is preserved). */
  review_paths: ReviewPathsResponse;
  /**
   * `null` means NOT EVALUATED (e.g. no --policy-file), never "no violations".
   * An evaluated run that found nothing is an object with `passed` and `violations: []`.
   */
  policy: PrCheckResponse | null;
  timeline: ViolationLedgerEntry[];
  /** Aggregate of `review_paths` truncation, including per-symbol flags. */
  truncation: { symbols: boolean; fanout: boolean; depth: boolean };
  provenance: {
    /** Copy-pasteable commands behind the populated sections. */
    commands: string[];
    graph: {
      base_snapshot: string;
      head_snapshot: string;
      base_digest: string;
      head_digest: string;
    };
    /** Present only when something could not be produced. */
    unavailable?: { policy?: string; timeline?: string };
  };
}

interface ViolationLedgerEntry {
  stable_key: number;
  rule: string;
  class: "new" | "existing" | "resolved" | "regression";
  commit: string;
  ts: string;
  symbol?: string;
}
```

Exits **0** even when a section is unavailable — a missing optional section is not an error. Failing to
produce `review_paths` (the section defining the change under review) is the only fatal case. Unreadable
ledger lines are skipped with a warning on **stderr**, so stdout stays parseable.

OpenSpec: `openspec/changes/add-review-workflow-export/`.

---

## 9. `slice`

```bash
rgctl -f json slice FILE --line N --variable VAR [--function NAME] \
  [--view text|cfg|pdg] [--direction backward|forward] [--taint] [--with-alias]
```

`--function` is optional (auto-resolved from `file:line`). Does **not** require prior `discover --with-cfg` — lazily builds/caches the target function in the v3 CFG/PDG archive. Response shape depends on **`--view`** and **`--taint`**.

### `--view text` (default)

```typescript
interface SliceTextResponse {
  schema_version: 1;
  file: string;
  criterion: { line: number; variable: string };
  direction: "backward" | "forward";
  reduction_percent: number;
  lines: number[];              // source lines in the slice
  nodes: PdgNode[];             // PDG subgraph
  edges: PdgEdge[];
}
```

### `--view cfg`

```typescript
interface SliceCfgResponse {
  schema_version: 1;
  file: string;
  function: string;
  view: "cfg";
  nodes: CfgBlockNode[];
  edges: CfgEdgeNode[];
}
```

### `--view pdg`

Same topology as inspect PDG (`view: "pdg"`).

### `--taint`

Flat summary (no graph topology):

```typescript
interface SliceTaintResponse {
  schema_version: 1;
  file: string;
  function: string;
  line: number;
  variable: string;
  taint: true;
  flows: number;
  vulnerable: number;
}
```

### Shared graph primitives

```typescript
interface PdgNode {
  id: string;       // "node_0", …
  line: number;
  label: string;
  kind: string;
  defined?: string[];
  used?: string[];
}

interface PdgEdge {
  source: string;
  target: string;
  kind: "data" | "control" | string;
  variable?: string;  // data deps only
}

interface CfgBlockNode {
  id: string;       // "block_0", …
  block_index: number;
  start_line: number;
  end_line: number;
  statements: { line: number; kind: string; text: string }[];
}

interface CfgEdgeNode {
  source: string;
  target: string;
  kind: string;   // "next", "iftrue", "iffalse", …
}
```

### jq

```bash
# Lines touched by backward slice
rgctl -f json slice src/.../Foo.java --line 42 --variable x --function Foo \
  | jq '.lines'

# Taint counts only
rgctl -f json slice src/.../Foo.java --line 10 --variable input --function Foo --taint \
  | jq '{flows, vulnerable}'
```

---

## 10. `inspect`

```bash
rgctl -f json inspect SYMBOL cfg|pdg|dom [layer options]
```

Prefer `discover --with-cfg` for a pre-built whole-repo archive; otherwise individual functions may appear after lazy `slice` / `cpg flows` appends.

### CFG layer

```typescript
interface InspectCfgResponse {
  schema_version: 1;
  symbol: string;
  layer: "cfg";
  pruned: boolean;
  nodes: CfgBlockNode[];
  edges: CfgEdgeNode[];
}
```

### PDG layer

```typescript
interface InspectPdgResponse {
  schema_version: 1;
  symbol: string;
  layer: "pdg";
  nodes: PdgNode[];
  edges: PdgEdge[];
  data_deps: number;
  control_deps: number;
}
```

### Dominance layer

```typescript
interface InspectDomResponse {
  schema_version: 1;
  symbol: string;
  layer: "dom";
  nodes: { block_index: number; start_line: number; end_line: number }[];
  idom: { block: number; immediate_dominator: number }[];
  frontiers?: { block: number; frontier_blocks: number[] }[];  // with --frontiers
}
```

Block references use integer **`block_index`** (sorted by `start_line`), not string ids.

### jq

```bash
rgctl -f json inspect ShoppingCartService pdg --edge-layer data \
  | jq '{data: .data_deps, nodes: [.nodes[] | {line, label}]}'
```

**Diagram formats:** `-f mermaid` and `-f graphviz` emit diagram **text** (not JSON) for cfg/dom layers.

---

## 11. `export` (file formats)

`export` writes to **`--export-output`**; stdout is a one-line summary (unless global `-o` redirects).

```bash
rgctl export --export-format json --export-output graph.json --query all
rgctl export --export-format mermaid --export-output clearCart.mmd --query 'name:clearCart'
```

| `--export-format` | File content |
|-------------------|--------------|
| `json` | Graph snapshot JSON (filtered when `--query` ≠ `all`) |
| `graphml` | GraphML XML |
| `graphviz` | DOT |
| `mermaid` | Mermaid flowchart |
| `obsidian` | Obsidian vault directory (one markdown note per doc heading; needs markdown `discover` + `content_store.bin`) |
| `okf` | Open Knowledge Foundation JSON entity bundle (doc headings + bodies) |

`obsidian` and `okf` export **doc heading modules** from the graph; use `--query all`. Output for `obsidian` is a **directory** (`--export-output "$REPO/vault"`), not a single file.

`--query` uses **filter syntax** (`all`, `name:Foo`, `type:Function`, `functions`) — not `find` patterns. The summary line reports the filtered node/edge counts (or note count for Obsidian).

---

## 12. On-disk JSON after `discover`

These files are written under `.rgctl/` (and copied into `.rgctl/dashboard/` for the UI). They are **not** emitted on stdout but are stable inputs for custom tooling.

| Path | `schema_version` | Purpose |
|------|------------------:|---------|
| `dashboard/manifest.json` | 1 | Bundle metadata, phase flags, metric summary |
| `dashboard/metagraph.json` | 2 | Package-level graph for LOD UI |
| `dashboard/cfg_index.json` | 1 | CFG function catalog |
| `dashboard/slice_index.json` | 1 | Slice/PDG function catalog |
| `dashboard/dataflow_index.json` | 1 | Dataflow function catalog |
| `dashboard/taint_index.json` | 1 | Taint summary (`discover --with-cfg`) |
| `dashboard/taint/{uuid}.json` | 1 | Per-function taint flows |
| `dashboard/slice/{uuid}.json` | 1 | Per-function source + PDG bundle |
| `dashboard/cfg/{uuid}.json` | 1 | Per-function CFG preview |
| `file_hashes.json` | — | Incremental discover state |
| `content_store.bin` | — | Blake3-keyed blob store for truncated markdown bodies / large files (`body_ref`, `blob_ref`) |

### `manifest.json` (excerpt)

```json
{
  "schema_version": 1,
  "phases": { "0": "complete", "4": "complete", "8": "pending" },
  "graph": {
    "payload_path": "graph_payload.bin",
    "payload_format": "columnar_v2",
    "node_count": 1842,
    "edge_count": 4103
  },
  "analysis": {
    "cfg_available": true,
    "taint_available": true,
    "taint_flow_count": 12,
    "taint_vulnerable_count": 3
  },
  "metrics": {
    "function_count": 412,
    "avg_complexity": 1.2
  }
}
```

### `taint_index.json`

```json
{
  "schema_version": 1,
  "available": true,
  "detail_dir": "taint",
  "function_count": 8,
  "total_flows": 12,
  "vulnerable_flows": 3,
  "functions": [
    {
      "function_id": "uuid",
      "name": "ShoppingCartService",
      "file_path": "src/main/java/.../ShoppingCartService.java",
      "flow_count": 2,
      "vulnerable_count": 1
    }
  ]
}
```

### `taint/{uuid}.json` flow entry

```json
{
  "id": 0,
  "variable": "userInput",
  "source_type": "HttpParameter",
  "sink_type": "SqlQuery",
  "severity": 10,
  "vulnerable": true,
  "sanitizers": [],
  "source_line": 42,
  "sink_line": 88,
  "source_text": "...",
  "sink_text": "...",
  "path_lines": [42, 55, 88],
  "path_statements": ["...", "...", "..."]
}
```

Binary artifacts (`graph.snapshot.bin`, `graph_payload.bin`, `blast_engine.snapshot.bin`) use internal columnar formats — use CLI JSON or `export --export-format json` for portable graph access.

---

## 13. Exit codes

| Command | `0` | `1` |
|---------|-----|-----|
| `discover` | Success | Failure |
| `find` / `callers` / `relations` / … | Success | Query/IO error |
| `blast-radius` | Success, or policy skipped | `--policy-file` + `policy_status == "VIOLATED"` (JSON still on stdout) |
| `check` | `passed == true` | `passed == false` |
| `slice` / `inspect` / `metrics` / `export` | Success | Error |
| `install` | Skill files written or unchanged | Missing `--skill`, dest differs without `--force` (`skipped_exists`; JSON still on stdout), or I/O error |

**CI pattern:** capture stdout first, then check `$?`.

```bash
out=$(rgctl -f json blast-radius Foo --policy-file policy.json) || ec=$?
echo "$out" | jq .
exit "${ec:-0}"
```

---

## 14. Parsing recipes

### Python

```python
import json, subprocess

def rgctl_json(repo: str, *args: str) -> dict:
    cmd = ["rgctl", "-r", repo, "-f", "json", *args]
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out)

doc = rgctl_json("/path/to/coolstore", "blast-radius", "CartEndpoint")
assert doc["schema_version"] == 2
for caller in doc["topology"]["direct_callers"]:
    print(caller["id"], caller["fqn"])
```

### Node.js

```javascript
import { execFileSync } from "node:child_process";

function rgctlJson(repo, ...args) {
  const out = execFileSync("rgctl", ["-r", repo, "-f", "json", ...args], {
    encoding: "utf8",
  });
  return JSON.parse(out);
}

const inv = rgctlJson(process.env.REPO, "find", "--type", "function", "--count-only");
const total = inv.total;
```

### CI ingestion gate

```bash
metrics=$(rgctl -f json discover .)
nodes=$(echo "$metrics" | jq '.metrics.nodes_generated')
test "$nodes" -gt 100
```

### Chaining discover → query

```bash
rgctl -f json discover . | tee discover.json
rgctl -f json find --type function --count-only | jq '.total'
```

---

## 15. `semantic`

Opt-in embedding index + query. Types: `src/cli/semantic_output.rs`.

### `semantic index`

```bash
rgctl -r "$REPO" -f json semantic index
rgctl -r "$REPO" -f json semantic index --scope docs --embedder hash
# extras: --embedder code-daemon|hash   --embed-bodies
```

`--scope` on **index**: `function` (default), `docs` (`:Module` `kind=heading` + `kind=code_block`), or `all`. Doc embeddings read `body_text` or `content_store.bin` via `body_ref`. Function vectors use declaration metadata unless `--embed-bodies`.

```typescript
type SemanticIndexJsonResponse = {
  schema_version: 2;
  model_id: string;            // e.g. vocab-accumulate-v1; +bodies when --embed-bodies
  dimensions: number;          // default 256
  functions_indexed: number;   // entry count (doc sections when --scope docs; field name is legacy)
  path: string;                // .rgctl/semantic_index.bin
  graph_digest?: string;
  build_stats?: {
    total: number;
    reused: number;
    embedded: number;
    removed: number;
  };
};
```

Text mode prints `Indexed N functions` — same count as `functions_indexed` (not always functions when `--scope docs`).

```bash
rgctl -r "$REPO" -f json semantic index | jq '{model_id, dimensions, functions_indexed}'
```

### `semantic distill`

Teacher-embed `vocab_tokens.txt` into an RBVK blob. Copy the file to `crates/rgctl-analysis/assets/vocab_matrix.bin` and rebuild to compile `vocab-accumulate-v2`. Teacher cannot be `vocab` (that would distill the table from itself). Default teacher is `code-daemon`; `--embedder hash` is for tests / offline CI.

```bash
rgctl -r "$REPO" -f json semantic distill --matrix vocab_matrix.bin --embedder hash
rgctl -r "$REPO" semantic distill --matrix crates/rgctl-analysis/assets/vocab_matrix.bin --embedder code-daemon
```

```typescript
type SemanticDistillJsonResponse = {
  schema_version: 1;
  path: string;
  tokens: number;
  dimensions: number;
  teacher_model_id: string;
  compiled_model_id: string;  // vocab-accumulate-v2
};
```

### `semantic query`

```bash
rgctl -r "$REPO" -f json semantic query "checkout flow" --limit 10
rgctl -r "$REPO" -f json semantic query "checkout flow" --scope docs --limit 10
```

No `--embedder` on query — uses the model saved in `semantic_index.bin`. `--scope docs` on query does **not** filter hits (except `--scope community`); build the index with matching `--scope` first.

```typescript
type SemanticHitJson = {
  node_id: string;
  name: string;
  qualified_name?: string;
  file_path?: string;
  distance: number;            // Hamming
  score: number;
  fused_score?: number;
  ranking?: string;            // e.g. "fusion"
};

type SemanticQueryJsonResponse = {
  schema_version: 3;
  query: string;
  model_id: string;
  dimensions: number;
  hits: SemanticHitJson[];
  expansion?: object;          // optional query expansion payload
};
```

```bash
rgctl -r "$REPO" -f json semantic query "OrderService" --limit 5 \
  | jq '.hits[:5] | map({name, score, file_path})'
rgctl -r "$REPO" -f json semantic query "cart" --scope community --limit 5 \
  | jq '.hits[].name'
```

---

## 16. `communities`

List / refresh heuristic labels over **Fast-Leiden** clusters ($\mu+4\sigma$ hub strip). Types: `src/cli/communities.rs`.

```bash
rgctl -r "$REPO" -f json communities list
rgctl -r "$REPO" -f json communities label --write
```

```typescript
type CommunitiesJsonResponse = {
  schema_version: 1;
  modularity: number;
  written: boolean;            // true after `label --write`
  communities: Array<{
    id: number;
    label: string;
    member_count: number;
  }>;
};
```

```bash
rgctl -r "$REPO" -f json communities list | jq '.communities[:10]'
rgctl -r "$REPO" -f json communities list | jq '{modularity, n: (.communities|length)}'
```

See also `inventory --by community` (User Guide §6).

---

## 16b. `clones`

Clone groups via Function `code_hash` (**exact** Type-1), `token_bloom` Jaccard (**bloom** candidates), or CFG SESE hammock Weisfeiler-Lehman canonical hashing (**fragment** sub-function clones). Query-time / sidecars `.rgctl/clones.json` / `.rgctl/clones.bloom.json` / `.rgctl/clones.fragment.json` — **not** topology edges. Distinct from `semantic query`. Types: `crates/rgctl-analysis/src/clones.rs`, `crates/rgctl-analysis/src/fragment_clones.rs`, CLI `src/cli/clones.rs`. Design: [clone-detection-design.md](design/clone-detection-design.md). Guide: [Clone Detection](https://rgctl.io/docs/guides/clone-detection/).

```bash
rgctl -r "$REPO" -f json clones --mode exact [--min-loc N] [--exclude GLOB] [--lang ID]
rgctl -r "$REPO" -f json clones --mode bloom [--threshold 0.85] [--min-loc N] [--exclude GLOB]
rgctl -r "$REPO" -f json clones --mode fragment [--seed SYMBOL|FILE:LINES] [--lines START-END] [--min-statements N] [--max-statements N] [--threshold F]
rgctl -r "$REPO" -f json clones SYMBOL --file PATH [--class C] [--line N]
```

### Schema v1: Whole-function clones (`exact` | `bloom`)

```typescript
type CloneReport = {
  schema_version: 1;
  mode: "exact" | "bloom";
  graph_digest: string;
  filters: {
    min_loc?: number;       // default 5
    exclude: string[];      // path-component or path-substring needles
    language?: string;
  };
  threshold?: number;       // bloom min Jaccard (default 0.85)
  candidates?: boolean;     // true for bloom — not Type-1
  group_count: number;
  groups: Array<{
    mode: "exact" | "bloom";
    hash?: string;          // exact only
    size: number;
    members: Array<{
      id: string;
      name: string;
      file?: string;
      start_line?: number;
      end_line?: number;
      loc?: number;
    }>;
    confidence?: number;    // 1.0 exact; Jaccard for bloom
    score?: number;         // bloom: min pairwise Jaccard
  }>;
  seed?: {                  // present for symbol-scoped clones
    id: string;
    name: string;
    file?: string;
    start_line?: number;
    end_line?: number;
    loc?: number;
  };
};
```

### Schema v2: Sub-function fragment clones (`fragment`)

```typescript
type FragmentCloneReport = {
  schema_version: 2;
  mode: "fragment";
  graph_digest: string;
  filters: {
    min_statements: number; // default 3
    max_statements: number; // default 15
    threshold: number;      // default 1.0 (exact structural)
    exclude: string[];
  };
  seed?: {
    file: string;
    start_line: number;
    end_line: number;
    enclosing_function?: string;
    structural_hash: string;
  };
  group_count: number;
  groups: Array<{
    structural_hash: string;
    size: number;
    score: number;
    members: Array<{
      id: string;
      name: string;
      file: string;
      start_line: number;
      end_line: number;
      enclosing_function: string;
      statement_count: number;
    }>;
  }>;
};
```

Ambiguous symbols emit the structured-query envelope (`error: "ambiguous_symbol"`, `schema_version` 2) — disambiguate with `--file` / `--class` / `--line`.

```bash
# Exact Type-1 clones
rgctl -r "$REPO" -f json clones --exclude test \
  | jq '{group_count, top: [.groups[:3][] | {size, hash: .hash[0:12], names: [.members[].name]}]}'

# Bloom candidates
rgctl -r "$REPO" -f json clones --mode bloom --threshold 0.9 --exclude test \
  | jq '{candidates, threshold, top: [.groups[:3][] | {size, score, names: [.members[].name]}]}'

# Fragment clone query scoped to a seed loop/region
rgctl -r "$REPO" -f json clones --mode fragment --seed process_orders --lines 3-8 \
  | jq '{group_count, seed, groups: [.groups[] | {hash: .structural_hash, members: [.members[] | {fn: .enclosing_function, lines: "\(.start_line)-\(.end_line)"}]}]}'
```

---

## 17. `cpg`

Hybrid CPG façade. **`cpg flows`** lazy-builds CFG/PDG for the target function (no upfront `--with-cfg`; `--function` optional; `--with-alias` supported). **`cpg mutations`** and whole-repo field-write index still need `discover --with-cfg`. Types: `crates/rgctl-analysis/src/cpg.rs` + `src/cli/cpg.rs`. All JSON payloads use `schema_version: 1`.

### `cpg status`

```bash
rgctl -r "$REPO" -f json cpg status
```

```typescript
type CpgStatus = {
  schema_version: 1;
  archive_path: string;
  archive_present: boolean;
  function_count: number;
  graph_digest?: string;
  field_write_index_present: boolean;
  field_write_count: number;
  ast_skeleton_present: boolean;
  ast_skeleton_count: number;
};
```

### `cpg mutations`

```bash
rgctl -r "$REPO" -f json cpg mutations --type ShoppingCart --exclude-ctors
```

```typescript
type CpgMutationsResult = {
  schema_version: 1;
  type_name: string;
  exclude_ctors: boolean;
  member?: string;
  include_unresolved: boolean;
  mutations: Array<{
    file: string;
    line: number;
    code: string;
    member: string;
    function: string;
    is_constructor: boolean;
    receiver_local?: string;
    receiver_type?: string;
    kind: string;
  }>;
};
```

### Other subcommands

| Subcommand | Primary keys |
|------------|--------------|
| `cpg function <Symbol>` | `id`, `name`, `has_l_proc`, … |
| `cpg calls <Symbol>` | `edges[]` (`direction`, `name`, `id`), `function_id`, `function_name` (no `edges_sample` / `returned`) |
| `cpg reachability --from <UUID> --to <UUID>` | `schema_version: 1`, `from`, `to`, `assessment` |
| `cpg flows …` | `steps[]`, `lines[]`, `direction`, `variable`, `schema_version` |
| `cpg export` | writes a **file** (`--export-format` / `--export-output`); `-f json` emits `{"schema_version": 1, "output": ...}` |

```bash
rgctl -r "$REPO" -f json cpg status | jq '{archive_present, function_count, field_write_count}'
rgctl -r "$REPO" -f json cpg mutations --type ShoppingCart --exclude-ctors \
  | jq '.mutations | length'
rgctl -r "$REPO" -f json cpg calls priceShoppingCart | jq '.edges[:10]'
```

`cpg reachability` uses symbol IDs returned by `find`. Run
`discover --with-cfg` to build the graph and CFG/PDG archive for the current
revision. The CLI returns `candidate` when the indexed graph contains a possible
invocation path. It returns `unknown` when the graph has no candidate path, an
endpoint is absent, or the archive is missing or stale. An `excluded` assessment
requires complete invocation coverage from a provider. The CLI currently uses
indexed edges, which can establish candidates.

---

## 18. `vuln triage` / `deps check` / `vuln analyze` / `taint`

OSV supply-chain + reachability (does **not** run on discover). Parse uses the [`osv`](https://crates.io/crates/osv) schema crate; OpenVEX via [`openvex`](https://crates.io/crates/openvex). Types: `rgctl-security`. Analyze `schema_version` is **1**.

```bash
rgctl -f json vuln triage --osv ./advisory.json
rgctl -r "$REPO" -f json deps check --osv ./advisory.json --include-jars lib
rgctl -r "$REPO" -f json find --package 'com.fasterxml.jackson.core:jackson-databind' -t import
rgctl -r "$REPO" -f json callers ObjectMapper --methods readValue,writeValueAsString
rgctl -r "$REPO" -f json blast-radius <Symbol> --classify-boundary
rgctl -r "$REPO" -f json taint --sink ObjectMapper.readValue --source external   # needs discover --with-cfg
rgctl -r "$REPO" -f json vuln analyze --osv ./advisory.json --include-jars lib   # lazy per-call-site PDG (no --with-cfg needed)
rgctl -r "$REPO" -f json vuln analyze --osv ./advisory.json --strict-reachability  # fail-closed CI gate
rgctl -r "$REPO" -f sarif vuln analyze --osv ./advisory.json -o findings.sarif     # SARIF 2.1.0 output
```

`deps check` verdict: `not_affected` | `affected_candidate`. Analyze `exploitability`: `not_affected` | `not_exploitable` | `exploitable` | `under_investigation`. Bundled JAR / `node_modules` scans are **opt-in**. `vuln analyze` lazily hydrates CFG/PDG per matched call site — **`discover --with-cfg` is no longer required for `vuln analyze`** (it reuses the archive if present, builds lazily otherwise; standalone `taint --sink` still requires `--with-cfg`).

### New fields (vuln-reachability-tier1-overhaul)

| Field | Location | Description |
|---|---|---|
| `packages[].symbol_coverage` | `vuln triage` | `{"coverage": "explicit", "symbols": [...]}` or `{"coverage": "unspecified"}`. Explicit when OSV provides method/function names; unspecified otherwise. Never emit `not_exploitable` from an unspecified advisory when the package IS imported. |
| `packages[].ranges[]` | `vuln triage` | Multi-interval version ranges: `[{"introduced": "1.0.0", "upper": {"kind": "fixed", "version": "1.2.5"}}, ...]`. Replaces single `introduced`/`fixed` fields (backward-compat single-range fields still present). `LastAffected` upper bounds are inclusive. |
| `packages[].introduced` / `packages[].fixed` | `vuln triage` | Backward-compat: first range's bounds. Prefer `ranges[]` for multi-branch advisories. |
| `--strict-reachability` | `vuln analyze` CLI flag | Elevates `under_investigation` verdicts (call-graph-reachable sinks with inconclusive PDG, or unspecified-symbol advisories with non-zero import hits) to `exploitable` for fail-closed CI gating. |
| `-f sarif` | `vuln analyze` output format | Emits SARIF 2.1.0 JSON with `codeFlows`/`threadFlows` listing `file:line` for each call site. Consumable by GitHub Code Scanning and other SARIF-compatible tools. |
| `sink_taint.caller_chains[]` | `vuln analyze` | Structural upstream caller / `BlastRadiusEngine` chains reaching matched sink call sites (omitted when empty), distinct from `sink_taint.paths[]` (proven external→sink PDG taint flows). |
| `sink_taint.all_sites_mitigated` | `vuln analyze` | `true` when every discovered call site passes constant literals or is dominated by inline sanitizers along all PDG paths (`InlineMitigationsAlreadyExist`). |
| `openvex.statements[].products[]` | `vuln analyze` | Now canonical Package URLs: `pkg:maven/com.example/lib@2.13.5`, `pkg:npm/express@4.18.2`, `pkg:cargo/serde@1.0`, etc. Downstream VEX processors and SBOM tools can correlate these directly. |

### Epistemic verdict ladder

| Condition | Default verdict | With `--strict-reachability` |
|---|---|---|
| Package not present / version not in range | `not_affected` | (unchanged) |
| `SymbolCoverage::Unspecified` + `import_hits == 0` | `not_exploitable` | (unchanged) |
| `SymbolCoverage::Unspecified` + `import_hits > 0` | `under_investigation` | `exploitable` |
| `SymbolCoverage::Explicit` + 0 callers (direct dep) | `not_exploitable` | (unchanged) |
| `SymbolCoverage::Explicit` + callers + proven taint | `exploitable` | (unchanged) |
| `SymbolCoverage::Explicit` + callers + constant/sanitizer | `not_exploitable` (InlineMitigationsAlreadyExist) | (unchanged) |
| `SymbolCoverage::Explicit` + callers + inconclusive PDG | `under_investigation` | `exploitable` |

### Lockfile support (Tier-1)

`deps check` now automatically reads pinned lockfiles alongside declared manifests:

| Lockfile | Ecosystem |
|---|---|
| `Cargo.lock` | crates.io |
| `go.sum` | Go |
| `gradle.lockfile` | Maven (Gradle) |
| `Package.resolved` | SwiftPM |
| `vcpkg.json` | vcpkg (C/C++) |
| `conan.lock` | Conan (C/C++) |
| `package-lock.json` v2/v3 | npm |
| `pnpm-lock.yaml` | npm (pnpm) |
| `yarn.lock` v1/Berry | npm (Yarn) |
| `uv.lock`, `poetry.lock` | PyPI |
| `Pipfile.lock` | PyPI |
| `requirements.txt` (pinned) | PyPI |
| `packages.lock.json` | NuGet |
| `composer.lock` | Packagist |
| `Gemfile.lock` | RubyGems |
| `pubspec.lock` | Pub (Dart) |
| `mix.lock` | Hex (Elixir) |
| `Puppetfile.lock` | Puppet Forge |
| `*.rockspec` | LuaRocks |

Human guide: [Vulnerability and OSV Supply-Chain Analysis](https://rgctl.io/docs/guides/vulnerability-and-osv-analysis/) · [Agent pack](https://rgctl.io/docs/guides/agent-skill/) · skill workflow `vuln`.

---

## 19. `install`

Install the embedded **agent pack** (meta skill `rgctl`, companion skills such as `rgctl-review`, slash commands such as `/rgctl:review` for commands-enabled adapters, optional policy). Does **not** require a prior `discover` and does **not** run `discover`. Types: `src/cli/install_output.rs`. `schema_version` is **3** (`writes[].kind` may be `skill` | `meta` | `command` | `policy`).

Human-readable install reference: [Agent pack walkthrough](https://rgctl.io/docs/guides/agent-skill/).

```bash
rgctl -r "$REPO" -f json install --skill [] [--with-policy] \
  [--tools cursor,claude,codex,agents|all] [-g] [--force]
rgctl -f json install --list-agents
```

Omitting **`--tools`** installs the default adapters: `cursor`, `claude`, `codex`, `agents`, `antigravity`. Use **`--tools all`** for every registry entry. Unknown ids in `--tools` are reported on stderr; if none are valid, exit **1**. **`--global`** is rejected for agents with `supports_global: false` in the registry.

### `install --list-agents`

Separate JSON payload (not install schema v2):

```typescript
type ListAgentsResponse = {
  schema_version: 1;
  command: "list-agents";
  list_agents: true;
  agents: Array<{ id: string; skills_path: string; supports_global: boolean; /* … */ }>;
  workflows: Array<{ id: string; title: string }>;
  rgctl_version: string;
};
```

```typescript
type InstallWriteStatus = "created" | "unchanged" | "overwritten" | "skipped_exists";
type InstallWriteKind = "skill" | "policy" | "meta";

type InstallResponse = {
  schema_version: 3;
  command: "install";
  skill: "rgctl";
  repo: string; // absolute install prefix (repo or home for -g)
  scope: "local" | "global";
  agents: string[];
  with_policy: boolean;
  force: boolean;
  writes: Array<{
    agent: string;
    workflow?: string;
    kind: InstallWriteKind;
    path: string;
    status: InstallWriteStatus;
    host?: "claude" | "codex" | "cursor"; // legacy compat when set
  }>;
};
```

Pass `--skill` and/or `--with-policy`. `--host` is deprecated (use `--tools`). Workflow markdown is `skills/rgctl/references/workflows.md`, copied into the pack at rgctl build time. If any write is `skipped_exists`, JSON is still printed and the process exits 1.

```bash
rgctl -r "$REPO" -f json install --skill | jq '.writes[] | {agent, workflow, kind, status}'
```

---

## 20. `writeback` (`verify` / `export` / `patch`)

Lossless round-trip verification, working-tree reconstruction, and piece-table span splicing over `.rgctl/content_store.bin` (`RGCS` v2) and `.rgctl/cst.archive.bin` (`RGCT` v1). Requires prior `rgctl discover . --lossless`. Types: `crates/rgctl-graph/src/writeback.rs` (`TrustLedgerReport`, `TrustLedgerEntry`, `TrustStatus`), CLI `src/cli/writeback.rs`. Design: [lossless-writeback-architecture.md](design/lossless-writeback-architecture.md).

```bash
rgctl -r "$REPO" -f json writeback verify [--languages LANGS] [--strict]
rgctl -r "$REPO" -f json writeback export --output ./reconstructed [--languages LANGS] [--file GLOB]
rgctl -r "$REPO" -f json writeback patch --rename old_fn=new_fn [--dry-run] [--output ./patched | --in-place] [--force]
rgctl -r "$REPO" -f json writeback patch --plan mutations.json [--dry-run] [--output ./patched | --in-place] [--force]
```

### TypeScript shape (`TrustLedgerReport`)

```typescript
type TrustStatus =
  | "verified_identical"
  | "patched_verified"
  | "skipped_non_tier1"
  | "conflict_rejected"
  | "syntax_error_rejected"
  | "parse_warning_passthrough";

interface TrustLedgerEntry {
  file: string;
  status: TrustStatus;
  blake3_before: string;
  blake3_after: string;
  macro_or_error_spans: [number, number][];
}

interface TrustLedgerReport {
  files_processed: number;
  files_verified_identical: number;
  bytes_written: number;
  edits_applied: number;
  entries: TrustLedgerEntry[];
}
```

```bash
rgctl -r "$REPO" -f json writeback verify | jq '{files_processed, files_verified_identical}'
rgctl -r "$REPO" -f json writeback patch --rename clearCart=resetCart --dry-run \
  | jq '{edits_applied, touched: [.entries[] | select(.status == "patched_verified") | .file]}'
```

---

## 21. `diff`

Cold/open columnar snapshot pair comparison (`SnapshotPair::open` + `digest_equal` + `diff_snapshots`). Types: `src/cli/diff.rs` (`DiffResponse`), `crates/rgctl-graph/src/snapshot_diff.rs`. Design: [graph-diff-design.md](design/graph-diff-design.md).

```bash
rgctl -f json diff <BASE_PATH> <HEAD_PATH>
```

### TypeScript shape

```typescript
interface DiffResponse {
  schema_version: 1;
  base: string;
  head: string;
  digest_equal: boolean;
  nodes_added: number;
  nodes_removed: number;
  nodes_changed: number;
  edges_added: number;
  edges_removed: number;
  timings: {
    wall_secs: number;
    open_secs: number;
    digest_secs: number;
    diff_secs: number;
  };
}
```

---

## 22. `dead-code`

Graph-reachability dead-code detection (`DeadCodeAnalyzer` over `PetGraphView` / `StructuralTopology` CSR). Types: `crates/rgctl-analysis/src/dead_code.rs`, `src/cli/dead_code.rs`, `src/cli/dead_code_output.rs`.

```bash
rgctl -f json dead-code [--confidence high,medium,low] [--entry-point PAT]...
                        [--exclude PAT]... [--include-tests] [--limit N]
```

Finds symbols that are unreachable from any entry point **and** are dead
roots — i.e. they have no incoming reference edges, or they only participate
in an *isolated dead cycle* (e.g. `dead_a <-> dead_b` mutual recursion with
zero callers outside the cycle). Downstream helpers of a dead root stay
suppressed (root-only semantics). Bodiless declarations (`.h` prototypes,
interface signatures — `callable_role == "declaration"`) are API surface
and never reported.

Entry points seeded automatically:

- `main` on the simple name segment — lowercase `main` in any language
  (Rust `main` / `crate::main`, Go, C/C++, Bash/Lua/Dart `main`), plus
  PascalCase `Main` in C#/F# sources (`Program.Main`), and Python `__init__`.
- Swift / Scala 3 `@main` attributes (via `AnnotatedWith` edges to an
  `Annotation` node; both plugins emit the `@`-spelled target so a same-repo
  `def main` cannot collide).
- Scala `object Main extends App` (subclasses of the `App` trait, including
  `extends Base with App` via `Implements` edges).
- Elixir OTP: `Application.start/2` (module named `…Application`) and
  GenServer/Supervisor behaviour callbacks (`init`, `handle_call`,
  `handle_cast`, `handle_info`, `handle_continue`, `terminate`,
  `code_change`, `format_status`, `child_spec`) — callbacks are seeded only
  in modules that actually adopt the behaviour (`use GenServer` /
  `@behaviour` edges).
- Framework / lifecycle annotations (`@RestController`, `@Service`,
  `@Scheduled`, `@Autowired`, `@Bean`, JAX-RS `@Path` / `@GET` / `@POST` /
  `@PUT` / `@DELETE` / `@PATCH`, JUnit-family `@Test`, …) — matched on the
  annotation's simple name, anchored and case-insensitive so look-alikes
  (`@TestVisible`, `@BeanFactory`) do not match.
- `ExposesRoute` edges and user-supplied `--entry-point` patterns.

Members of root *types* (annotated classes, `@main` structs, `extends App`
objects) are reached through qualified-name prefix propagation in the same
file — real graphs carry `Contains` edges only for File→Symbol, never
Type→Method. Propagated members seed the reachability BFS but are not
counted in `summary.entry_points`.

Confidence tiers reflect language visibility: unreferenced **public /
exported** symbols classify as `low` (intentional API seam candidates),
private ones as `high`. Visibility is derived once at extraction
(plugin-typed `SymbolVisibility`, `visibility` metadata, `modifiers`
tokens, or language rules — Go uppercase exports, Elixir `def`/`defp`,
C `static` linkage) and stored as 2 hot `NodeRow` bits (columnar format
v4), so the analyzer never decodes cold `NodeExtension` payloads: findings
are built entirely from hot columns and zero-copy string reads.

`--confidence` accepts only `high`, `medium`, `low` (comma-separated); invalid
level names exit non-zero instead of silently returning an empty report.
The filter is pushed into the analyzer — excluded tiers are skipped before
any finding allocation.

### TypeScript shape

```typescript
interface DeadCodeReport {
  schema_version: 1;
  summary: {
    total_symbols: number;   // analyzable symbols in scope
    reachable_symbols: number;
    dead_symbols: number;    // after --confidence filters, before --limit
    entry_points: number;
    returned: number;        // findings in the payload after --limit
  };
  findings: Array<{
    symbol_name: string;
    qualified_name: string | null;
    file_path: string | null;
    start_line: number | null;
    end_line: number | null;
    node_type: string;       // "Function" | "Class" | "Import" | ...
    kind: "unused_import" | "unreferenced_function" | "unreferenced_class"
        | "unreferenced_variable" | "unreferenced_module" | "unreferenced_type";
    confidence: "high" | "medium" | "low";
    reason: string;          // cycle findings mention "isolated dead cycle"
    node_id: string;         // UUID
  }>;                        // ordered: high confidence first, then file/line
}
```

---

## Verification

Schema fixtures are tested in CI:

```bash
cargo test --test cli_contracts -- cli_output:: subprocess_golden_path:: all_commands_sanity::
```

See [internal/integration-tests.md](internal/integration-tests.md) for the full coverage matrix.

---

## Related

- [user-guide.md](user-guide.md) — install, ecommerce-java walkthrough (CoolStore dual API), CLI examples
- Field catalogs — exhaustive tables later in this document (formerly `cli-output-schemas.md`)
- [HTTP Server and Dashboard](https://rgctl.io/docs/guides/http-server-and-dashboard/) — `rgctl serve`, dashboard, semantic HTTP API
- [internal/integration-tests.md](internal/integration-tests.md) — subprocess JSON contract and release perf gates

---

# Field catalogs (from former cli-output-schemas)

## Conventions matrix

| Convention | blast-radius | discover | structured query | metrics | check | slice | inspect | semantic | communities | cpg | install |
|------------|:------------:|:--------:|:----------------:|:-------:|:-----:|:-----:|:-------:|:--------:|:-----------:|:---:|:-------:|
| `schema_version` | ✅ v2 | ✅ v2 | ✅ v2 (v1 status) | ✅ v1 | ✅ v1 | ✅ v1 | ✅ v1 | ✅ v2/v3 | ✅ v1 | ✅ v1 | ✅ v1 |
| Typed `*_output.rs` / analysis types | ✅ | ✅ | ✅ (graph crate) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Explicit empty arrays | ✅ | — | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Omitted optional keys | — | — | — | ✅ | ✅ | ✅ | ✅ | ✅ | — | ✅ | — |
| Composable graph topology | ✅ | — | — | — | — | ✅ | ✅ | — | — | — | — |
| Stable node UUIDs (no nil) | ✅ | — | — | — | — | — | — | — | — | — | — |

**Tests:** See [internal/integration-tests.md](internal/integration-tests.md) for the full coverage matrix, harness design, and extension guide.

| Layer | Cargo target | Path | Covers |
|-------|--------------|------|--------|
| 1 — Unit schema | `cli_contracts` (`cli_output::`) | `tests/cli_contracts/cli_output/*.rs` | Typed `*_output.rs` fixtures, serde shapes |
| 2 — Golden path | `cli_contracts` (`subprocess_golden_path::`) | `tests/cli_contracts/cli_output/subprocess_golden_path.rs` | Discover + blast-radius pipelines, exit 1 |
| 3 — Full sanity | `cli_contracts` (`all_commands_sanity::`) | `tests/cli_contracts/cli_output/all_commands_sanity.rs` | All JSON commands, sandbox `-d`, platform rules |
| Fixture | — | `tests/fixtures/tiny_polyglot_repo/` | Java + Rust polyglot subprocess input |

```bash
cargo test --test cli_contracts -- cli_output:: subprocess_golden_path:: all_commands_sanity::
```

**Source:** `src/cli/blast_radius_output.rs` — `BLAST_RADIUS_SCHEMA_VERSION` is **2**.

---

## 1. `blast-radius` — schema v2

**Command:**

```bash
rgctl -f json blast-radius <SYMBOL> [--depth N] [--policy-file PATH] [--with-slices] [--class CLASS] [--file PATH]
```

**Flags:**

| Flag | Description |
|------|-------------|
| `--depth N` | Cap `topology.impact_zone` to upstream callers within **N incoming call hops** (hop 1 = direct callers). Omits `metrics.caller_depth_limit` when unset (full closure). Score is recomputed when capped. |
| `--policy-file` | Run policy guardrails on the (possibly depth-filtered) impact zone |
| `--with-slices` | Populate `gatekeeping.handoffs` (requires full graph path) |
| `--class` / `--file` | Disambiguate overloads |

**Optional warm path:** foreground `rgctl serve` is `POST /api/query` on `127.0.0.1:8080`. Daemon HTTP uses `/{reponame}/api/query`. See [HTTP Server and Dashboard](https://rgctl.io/docs/guides/http-server-and-dashboard/).

**Source:** `src/cli/blast_radius_output.rs`  
**Cache enrichment:** `crates/rgctl-analysis/src/macro_call_index.rs`, `macro_call_lookup.rs`

### Top-level

```json
{
  "schema_version": 2,
  "target": { },
  "metrics": { },
  "topology": { },
  "gatekeeping": { }
}
```

### `target` — identification metadata (v2)

| Field | Type | Description |
|-------|------|-------------|
| `id` | UUID string | Resolved graph node id |
| `symbol` | string | Bare function/method name |
| `class_context` | string \| null | Containing class or namespace when known |
| `file_path` | string | Project-relative source path (empty if unknown) |
| `language` | string | `"java"`, `"rust"`, `"python"`, or `"unknown"` |
| `signature` | string \| omitted | Method signature when known (overload disambiguation) |
| `canonical_fqn` | string | Uniform `Class::method` (e.g. `OrderService::process`) |

- `language` comes from graph `properties.language` (set by language plugins at extract time) or file-extension fallback.
- `signature` comes from graph `Node.signature` (tree-sitter during discover).
- `canonical_fqn` normalizes Java dot notation to double-colon form; Rust `module::fn` passes through.

### `metrics` — quantitative impact

| Field | Type | Description |
|-------|------|-------------|
| `score` | number | Impact score 0–100 |
| `direct_callers_count` | integer | Immediate caller count |
| `impact_zone_size` | integer | Transitive caller count (functions only); reflects `--depth` cap when set |
| `caller_depth_limit` | integer \| omitted | Present when `--depth N` was passed; echoes the hop cap applied to `impact_zone` |

### `topology` — graph layout

| Field | Type | Description |
|-------|------|-------------|
| `scc_component_id` | integer \| null | SCC index from engine; `null` on macro-index blast lookup cache hit |
| `direct_callers` | `SymbolContext[]` | Immediate callers |
| `impact_zone` | `SymbolContext[]` | Transitive upstream callers (filtered by `--depth` when set) |

**`SymbolContext`:**

```json
{
  "id": "UUID",
  "fqn": "string",
  "file_path": "string"
}
```

- `fqn` is language-native display text from graph `qualified_name` or bare `name`.
- **Route on `target.canonical_fqn` + UUIDs**, not parsed `topology.fqn`.
- **Nil UUID policy:** entries without a resolvable graph UUID are **omitted** from `topology` (never `00000000-…`).
- After `discover`, the blast lookup cache (`macro_call_index.db` / `.bin`) stores `direct_caller_ids`, `impact_zone_ids`, and target metadata for composable chaining.

### `gatekeeping` — policy and slice tracing

| Field | Type | Description |
|-------|------|-------------|
| `policy_status` | string | `"SKIPPED"` (default), `"PASS"`, or `"VIOLATED"` |
| `violations` | array | Structured policy violations (always present; `[]` when none) |
| `handoffs` | array | Slice seeds (always present; `[]` without `--with-slices`) |

**`SliceHandoff`:** `{ "callee": string, "param": string, "index": number }`

**`PolicyViolation`** (internally tagged; discriminant is `kind`):

| `kind` | Fields |
|--------|--------|
| `domain_isolation` | `source_domain`, `reached_domain`, `node` |
| `scale_failure` | `count`, `max` |
| `cascade_hazard` | `node`, `betweenness`, `threshold` |
| `sanitization_bypass` | `sink_line`, `path_trace`, `sanitizer_node` |

### Schema history (migration)

**Legacy flat JSON (removed)** — do not parse:

```json
{
  "symbol": "CartService",
  "score": 42.3,
  "direct_callers": ["authenticate"],
  "impact_zone": ["authenticate", "main"],
  "handoffs": []
}
```

**v1 (nested)** — replaced flat root keys with `target` / `metrics` / `topology` / `gatekeeping`. `schema_version: 1`.

**v2 (current)** — adds `target.language`, `target.signature`, `target.canonical_fqn`, and optional `metrics.caller_depth_limit` when `--depth N` is set. `schema_version: 2`.

| jq path (v2) | Replaces legacy |
|--------------|-----------------|
| `.metrics.score` | `.score` |
| `.topology.direct_callers[].fqn` | `.direct_callers[]` (bare names) |
| `.topology.impact_zone[].fqn` | `.impact_zone[]` |
| `.target.id` | (new) |
| `.target.canonical_fqn` | (new — prefer for routing) |
| `.gatekeeping.handoffs` | `.handoffs` (always present in v1+) |

**FQN policy:** route on `target.canonical_fqn` (`Class::method`) and `topology.*.id` (UUID). Treat `topology.*.fqn` as language-native display text only.

**Cache:** target metadata is written at `discover` into `macro_call_index.db` / `.bin`. Re-run `discover` after upgrading rgctl to populate v2 fields on cache hits.

### Example (Java, cache path)

```json
{
  "schema_version": 2,
  "target": {
    "id": "424d403b-1b2c-4a3d-8e9f-0c1b2a3f4e5d",
    "symbol": "process",
    "class_context": "OrderService",
    "file_path": "java/com/example/OrderService.java",
    "language": "java",
    "signature": "public void process(String orderId) {",
    "canonical_fqn": "OrderService::process"
  },
  "metrics": {
    "score": 25.05,
    "direct_callers_count": 1,
    "impact_zone_size": 3
  },
  "topology": {
    "scc_component_id": null,
    "direct_callers": [
      {
        "id": "8b2c4a3d-0c1b-4e5d-8e9f-424d403b1b2c",
        "fqn": "com.example.OrderController.checkout",
        "file_path": "java/com/example/OrderController.java"
      }
    ],
    "impact_zone": []
  },
  "gatekeeping": {
    "policy_status": "SKIPPED",
    "violations": [],
    "handoffs": []
  }
}
```

### Exit codes

- `0` — success
- `1` — `policy_status == "VIOLATED"` when `--policy-file` is set (JSON still emitted to stdout first)

---

## 1b. `serve` — HTTP dashboard

**Foreground HTTP (one repo):**

```bash
rgctl serve -r REPO [--open]
```

Binds `http://127.0.0.1:8080/` — dashboard at `/`, semantic search at `POST /api/semantic/query`. See [HTTP Server and Dashboard](https://rgctl.io/docs/guides/http-server-and-dashboard/).

**Requires:** prior `discover` producing `graph.snapshot.bin` under `{repo}/.rgctl/`.

---

## 2. `discover` — schema v2 (stdout JSON)

**Command:**

```bash
rgctl -f json discover PATH [--languages LANGS] [--exclude PATTERNS] [--with-security] \
  [--with-cfg] [--with-taint] [--with-git] [--scip PATH] [--write-json-graph]
```

**Source:** `src/cli/discover_output.rs`, `src/cli/discover_impl.rs`

With `-f json`, discover **suppresses** progress bars and human status lines on stderr (logging quiet unless `-v`). Artifacts under `.rgctl/` are still written.

**Stdout depends on flags:**

- Plain `rgctl -f json discover …` (no `--export-migration-hints`) emits a **DiscoverResponse** telemetry object (`command: "discover"`, `metrics`, `schema_version: 2`).
- `rgctl -f json discover … --export-migration-hints` writes `.rgctl/migration_plan.json` **and** emits the **migration plan JSON** on stdout (`preset`, `order_mode`, `steps[]`, `schema_version: 2`) instead of the DiscoverResponse telemetry object.

```json
{
  "schema_version": 2,
  "command": "discover",
  "metrics": {
    "files_discovered": 10921,
    "files_indexed": 10784,
    "files_skipped": 137,
    "nodes_generated": 231410,
    "edges_generated": 562067,
    "duration_ms": 18200
  }
}
```

Migration-hints stdout shape (when `--export-migration-hints` is set):

```json
{
  "schema_version": 2,
  "preset": "hybrid_default",
  "order_mode": "scheduled",
  "steps": [
    { "step": 1, "label": "com.example.pkg", "community_id": 0, "priority_score": 0.4 }
  ]
}
```

| Field | Source |
|-------|--------|
| `files_discovered` | `PipelineStats.files_discovered` |
| `files_indexed` | `PipelineStats.files_processed` |
| `files_skipped` | `PipelineStats.files_failed` |
| `nodes_generated` | `PipelineStats.nodes_created` |
| `edges_generated` | `PipelineStats.edges_created` |
| `duration_ms` | Full discover wall-clock (includes analysis + persist) |

Without `-f json`, discover remains human-readable text progress (unchanged).

### Artifacts on disk

| Path | When | Format |
|------|------|--------|
| `.rgctl/graph.snapshot.bin` | Always (default canonical graph) | Binary graph snapshot |
| `.rgctl/blast_engine.snapshot.bin` | Always | Binary blast engine snapshot |
| `.rgctl/macro_call_index.db` | Always | SQLite **blast-radius lookup cache** only (+ UUID + v2 target columns) |
| `.rgctl/macro_call_index.bin` | Always | Bincode companion index (same data family as `.db`) |
| `.rgctl/analysis_results.bin` | Always | Columnar analysis tables |
| `.rgctl/dashboard/` | When export succeeds | Static dashboard bundle (`index.html`, `manifest.json`, …) |
| `.rgctl/graph.db` / `.rgctl/graph.json` | `--write-json-graph` only | Legacy full graph JSON |
| `.rgctl/analysis/cfg_pdg.archive.bin` | `--with-cfg` / `--with-taint`, or lazy append from `slice` / `cpg flows` / `vuln analyze` | CFG + PDG archive (v3 TOC) |
| `.rgctl/osv/*.json` | `rgctl vuln fetch` or network `rgctl vuln scan` (never on `discover`) | Hydrated OSV v1.6 JSON advisories |
| `.rgctl/dep_stubs.bin` | `rgctl vuln analyze|scan --with-dep-stubs` (never on `discover`) | Compact JVM `.class` & vendor call-stub index for transitive sink stitching |
| `.rgctl/vuln-rules.d/*.yaml` | User-supplied declarative conditional CVE rules | Required trigger predicates (`required_patterns`, `missing_verdict`) |
| `.rgctl/analysis/*.json` | `--with-cfg` or `--with-taint` | Per-function analysis storage (taint, CFG, PDG) |
| `.rgctl/dashboard/taint_index.json` | `--with-cfg` or `--with-taint` | Dashboard taint catalog (see [json-api.md](json-api.md) §12) |

---

## 3. Structured query — schema v2 (field catalog)

**Commands:** `find`, `callers`, `callees`, `relations`, `inventory` (`schema_version` **2**); `status` (`schema_version` **1**).

**Source:** `crates/rgctl-graph/src/structured_query.rs`, `src/cli/structured_query.rs`, `src/cli/session_status.rs`

See [§5 Structured query verbs](#5-structured-query-verbs) for TypeScript shapes and jq recipes. `EntityRow.id` is the stable graph UUID (use with `blast-radius` and export filters).

---

## 4. `metrics` — schema v1

**Command:**

```bash
rgctl -f json metrics [--pagerank] [--betweenness] [--communities] [--churn] [--iterations N] [--include-tests]
```

**Source:** `src/cli/metrics_output.rs`, `src/cli/metrics.rs`

Default (no section flags) computes PageRank, betweenness, and communities; `--churn` after `discover --with-git`.

```json
{
  "schema_version": 1,
  "pagerank": {
    "top": [
      { "node": "UUID string", "pagerank": 0.0 }
    ],
    "converged": true,
    "iterations": 20,
    "max_delta": 0.0
  },
  "betweenness": [
    { "node": "UUID string", "score": 0.0 }
  ],
  "communities": {
    "count": 0,
    "modularity": 0.0,
    "assignments": 0
  }
}
```

| Section | When present | Notes |
|---------|--------------|-------|
| `pagerank` | `--pagerank` or default (all) | `top` capped at 20 nodes |
| `betweenness` | `--betweenness` or default | Top-level **array**, top 20 |
| `communities` | `--communities` or default | `assignments` = number of labeled nodes |

Omitted keys: sections not requested are **absent** (not `null`, not `[]`). Serialization uses `Option` + `#[serde(skip_serializing_if = "Option::is_none")]` via `MetricsJsonResponse`.

---

## 5. `check` — schema v1

**Command:**

```bash
rgctl -f json check --policy-file PATH
```

**Source:** `src/cli/check_output.rs`

```json
{
  "schema_version": 1,
  "policy": "path/to/policy.json",
  "violations": [
    {
      "symbol": "string",
      "error": "string",
      "violation": "string"
    }
  ],
  "passed": true
}
```

| Field | Type | Description |
|-------|------|-------------|
| `policy` | string | Path passed to `--policy-file` |
| `violations` | array | Always present; empty when passing |
| `passed` | boolean | `true` iff `violations` is empty |

**Violation entry** (one of `error` or `violation`; the other is omitted):

```json
{ "symbol": "foo", "error": "engine or policy error text" }
```

```json
{ "symbol": "foo", "violation": "cascade hazard: node … betweenness …" }
```

### Exit codes

- `0` — `passed == true`
- `1` — `passed == false`

---

## 6. `slice` — schema v1

**Command:**

```bash
rgctl -f json slice FILE --line N --variable VAR [--view cfg|pdg|text] [--direction backward|forward] [--taint]
```

**Source:** `src/cli/slice_output.rs`

### CFG view (`--view cfg`)

```json
{
  "schema_version": 1,
  "file": "string",
  "function": "string",
  "view": "cfg",
  "nodes": [
    {
      "id": "block_0",
      "block_index": 0,
      "start_line": 1,
      "end_line": 5,
      "statements": [
        { "line": 1, "kind": "Expression", "text": "let x = 1;" }
      ]
    }
  ],
  "edges": [
    { "source": "block_0", "target": "block_1", "kind": "next" }
  ]
}
```

### PDG view (`--view pdg`)

```json
{
  "schema_version": 1,
  "file": "string",
  "function": "string",
  "view": "pdg",
  "nodes": [
    { "id": "node_0", "line": 42, "label": "let tmp = ctx;", "kind": "Expression" }
  ],
  "edges": [
    { "source": "node_1", "target": "node_0", "kind": "data", "variable": "ctx" }
  ]
}
```

### Text slice view (default `--view text`)

Includes line list **and** PDG subgraph topology for the slice:

```json
{
  "schema_version": 1,
  "file": "string",
  "criterion": { "line": 42, "variable": "ctx" },
  "direction": "backward",
  "reduction_percent": 65.0,
  "lines": [40, 42],
  "nodes": [ { "id": "node_0", "line": 42, "label": "...", "kind": "..." } ],
  "edges": [ { "source": "node_1", "target": "node_0", "kind": "data", "variable": "ctx" } ]
}
```

### Taint mode (`--taint`)

```json
{
  "schema_version": 1,
  "file": "string",
  "function": "string",
  "line": 0,
  "variable": "string",
  "taint": true,
  "flows": 0,
  "vulnerable": 0
}
```

---

## 7. `inspect` — schema v1

**Command:**

```bash
rgctl -f json inspect SYMBOL cfg|pdg|dom [layer options]
```

**Source:** `src/cli/inspect_output.rs`

### CFG layer

```json
{
  "schema_version": 1,
  "symbol": "string",
  "layer": "cfg",
  "pruned": false,
  "nodes": [ { "id": "block_0", "block_index": 0, "start_line": 1, "end_line": 5, "statements": [] } ],
  "edges": [ { "source": "block_0", "target": "block_1", "kind": "next" } ]
}
```

### PDG layer

```json
{
  "schema_version": 1,
  "symbol": "string",
  "layer": "pdg",
  "nodes": [
    { "id": "node_0", "line": 1, "label": "...", "kind": "...", "defined": ["x"], "used": ["y"] }
  ],
  "edges": [ { "source": "node_0", "target": "node_1", "kind": "control" } ],
  "data_deps": 0,
  "control_deps": 0
}
```

`defined` / `used` appear when `--def-use` is set.

### Dominance layer

```json
{
  "schema_version": 1,
  "symbol": "string",
  "layer": "dom",
  "nodes": [ { "block_index": 0, "start_line": 10, "end_line": 15 } ],
  "idom": [ { "block": 1, "immediate_dominator": 0 } ],
  "frontiers": [ { "block": 0, "frontier_blocks": [2, 3] } ]
}
```

Block references use stable **`block_index`** integers (sorted by `start_line`), not debug strings.

**Other formats:** `--format mermaid` and `--format graphviz` emit diagram text for CFG/dom layers (not JSON).

---

## 8. `export` — file output (not stdout JSON)

**Command:**

```bash
rgctl export --export-format json --export-output graph.json [--query "…"]
```

Writes to `-o`; stdout is a one-line summary unless output is redirected via global `-o`.

| `--format` | File content |
|------------|--------------|
| `json` | `CodeGraph::export_json()` (same family as `graph.db`) |
| `graphml` | GraphML XML |
| `graphviz` | DOT |
| `mermaid` | Mermaid flowchart |

---

## 9. `semantic`

See [json-api.md §15](json-api.md#15-semantic) for TypeScript shapes and jq recipes.

| Subcommand | `schema_version` | Source |
|------------|-----------------:|--------|
| `semantic index` | **2** | `SEMANTIC_INDEX_CLI_SCHEMA_VERSION` |
| `semantic query` | **3** | `SEMANTIC_QUERY_CLI_SCHEMA_VERSION` |
| `semantic distill` | **1** | teacher → RBVK write |

| Field (index) | Type | Notes |
|---------------|------|-------|
| `model_id` | string | Embedder / model id |
| `dimensions` | number | Default **256** |
| `functions_indexed` | number | Entries written |
| `path` | string | Index file path |
| `build_stats` | object? | Incremental counters |

| Field (query hit) | Type | Notes |
|-------------------|------|-------|
| `node_id` | string | Graph node UUID |
| `name` | string | Function name |
| `distance` | number | Hamming distance |
| `score` | number | Similarity or fused score |
| `fused_score` | number? | Present when fusion ranking applied |

---

## 10. `communities`

See [json-api.md §16](json-api.md#16-communities).

| Field | Type | Notes |
|-------|------|-------|
| `schema_version` | number | **1** |
| `modularity` | number | Newman Q |
| `written` | bool | True after `label --write` |
| `communities[].id` | number | Community id |
| `communities[].label` | string | Heuristic label |
| `communities[].member_count` | number | Members |

---

## 11. `cpg`

See [json-api.md §17](json-api.md#17-cpg). `flows` is lazy (no upfront `--with-cfg`); `mutations` still needs `discover --with-cfg`.

| Subcommand | Primary fields |
|------------|----------------|
| `status` | `archive_present`, `function_count`, `field_write_*`, `ast_skeleton_*` |
| `function` | `id`, `name`, `has_l_proc`, `is_constructor` |
| `calls` | `edges[]` |
| `mutations` | `mutations[]` (file, line, member, function, …) — needs `--with-cfg` |
| `flows` | `steps[]` — lazy CFG/PDG; `--function` optional; `--with-alias` |
| `export` | file output (`--format` / `--output`), not stdout JSON |

All `-f json` CPG payloads use `schema_version: 1`.

---

## 12. `install`

See [json-api.md §18](json-api.md#18-install). Source: `src/cli/install_output.rs`. Does not require `discover`.

| Field | Type | Notes |
|-------|------|-------|
| `schema_version` | number | **1** |
| `command` | string | Always `"install"` |
| `skill` | string | Always `"rgctl"` |
| `repo` | string | Absolute repository root |
| `force` | bool | Whether `--force` was set |
| `writes[].host` | string | `"claude"`, `"codex"`, or `"cursor"` |
| `writes[].path` | string | Absolute dest path |
| `writes[].status` | string | `created` / `unchanged` / `overwritten` / `skipped_exists` |

---

## 12b. `vuln` & `deps` — OSV Fetch, Reachability, OpenVEX & SARIF 2.1.0

**Source:** `crates/rgctl-security/`, `src/cli/vuln_deps.rs`. Never runs on `discover`.

```bash
rgctl -f json vuln fetch [--osv-api-url URL] [--output-dir DIR] [--sbom PATH]
rgctl -f json vuln triage --osv PATH
rgctl -f json deps check --osv PATH [--include-jars DIR] [--include-node-modules DIR]
rgctl -f json vuln analyze [--osv FILE_OR_DIR] [--from-report PATH] [--sbom PATH] \
  [--offline] [--with-dep-stubs] [--strict-reachability]
rgctl -f json vuln scan [--osv FILE_OR_DIR] [--from-report PATH] [--sbom PATH] \
  [--offline] [--osv-api-url URL] [--with-dep-stubs] [--strict-reachability]
rgctl -f sarif vuln scan --offline -o results.sarif
```

| Subcommand / Flag | `schema_version` | Primary fields |
|-------------------|-----------------:|----------------|
| `vuln fetch` | `1` (`u32`) | `command: "vuln fetch"`, `api_url`, `output_dir`, `packages_queried`, `advisories_matched`, `advisory_ids[]`, `cached_files[]` |
| `vuln triage` | `1` (`u32`) | `id`, `aliases[]`, `packages[].ranges[]` (`introduced`, `upper: {kind: "fixed"\|"last_affected"\|"open", version?}`), `packages[].symbol_coverage` (`explicit` \| `unspecified`) |
| `deps check` | `1` (`u32`) | `verdict` (`not_affected` \| `affected_candidate`), `checked[]`, `matched[]` (`ecosystem`, `name`, `version`, `provenance`, `in_range`, `is_direct`) |
| `vuln analyze` (single `--osv <file>`) | `"1"` (`string`) | `osv_id`, `deps_verdict`, `exploitability` (`not_affected` \| `not_exploitable` \| `exploitable` \| `under_investigation`), `phases[]`, `sink_taint?` (`call_sites[]`, `caller_chains[]`, `paths[]`, `all_sites_mitigated?`, `cfg_available`), `openvex` (canonical `pkg:` PURLs in `statements[].products[]`) |
| `vuln scan` (and batch `vuln analyze`) | `"1"` (`string`) | `command`, `counts` (`total`, `exploitable`, `under_investigation`, `not_exploitable`, `not_affected`), `results[]` (sorted by `osv_id`), `openvex` (merged multi-statement OpenVEX v0.2.0) |
| `-f sarif` (`vuln analyze` / `vuln scan`) | SARIF `"2.1.0"` | `runs[0].tool.driver.rules[]`, `runs[0].results[]` (`ruleId`, `level`, `locations[]`, `codeFlows[].threadFlows[].locations[]`) |

---

## Verification

```bash
# Typed schema sanity (unit fixtures per command)
cargo test --test cli_contracts cli_output::

# Subprocess golden path (discover + blast-radius)
cargo test --test cli_contracts subprocess_golden_path::

# Full platform I/O audit (all structured commands, sandbox -d)
cargo test --test cli_contracts all_commands_sanity::

# Combined CI gate
cargo test --test cli_contracts -- cli_output:: subprocess_golden_path:: all_commands_sanity::
```

---

## Remaining gaps

- **HTML dashboard:** still uses discover-time node properties, not CLI JSON shapes
- **Rust plugin:** does not set `properties.language` on graph nodes yet (v2 falls back to `.rs` extension)
- **Re-run `discover`** on repos indexed before P2 to populate blast lookup cache UUID + v2 target columns
