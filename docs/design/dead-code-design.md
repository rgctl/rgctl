# Dead-Code Reachability — Engineering Design

**Primary crates:** `rgctl-analysis`, `rgctl`  
**CLI:** `rgctl dead-code`

## 1. System Overview & Data Flow

Dead-code detection is a reachability analysis over the graph. It does not decide that deletion is safe; it reports symbols that are not reachable from modeled roots and assigns a confidence tier.

```text
Graph snapshot
  -> analyzable symbols + candidate roots
  -> framework/entry-point seeding
  -> BFS over reference/containment edges
  -> unreachable classification
  -> confidence tier + evidence
```

The analyzer runs on the typed CSR topology, with a columnar fast path that reads hot node columns without decoding cold metadata.

## 2. Algorithm

### Root seeding

- Language entry points: lowercase `main` and `__init__`; C#/F# `Main` in `.cs`/`.fs`.
- Elixir `Application.start/2`.
- Elixir OTP callbacks only when the enclosing module actually adopts a behaviour (`use GenServer` / `@behaviour`).
- Scala `extends App` / `extends Base with App`.
- Nodes with `ExposesRoute`.
- Nodes annotated by framework annotations (`@Service`, `@RestController`, `@Bean`, `@Inject`, mappings, endpoints, tests).
- Explicit `--entry-point` patterns.
- Members of a root type are propagated by qualified-name prefix within the same file; private members are excluded.

### Traversal

BFS traverses:

`Calls`, `Uses`, `References`, `Instantiates`, `Extends`, `Implements`, `Overrides`, `Injects`, `AnnotatedWith`, `ExposesRoute`, `Modifies`, and `Contains`.

`CoChangesWith` is deliberately excluded; temporal coupling is not execution reachability.

### Classification

Unreachable nodes are filtered by:

- inbound reference edges;
- import outbound references;
- bodiless declarations;
- visibility and confidence tier.

Kinds:

- unused import
- unreferenced function
- unreferenced class/struct/enum/interface
- unreferenced variable/constant
- unreferenced module
- unreferenced type alias

Confidence:

| Tier | Meaning |
|---|---|
| High | Unreferenced local/import or private symbol |
| Medium | Likely dead but may be an intentional seam |
| Low | Public API with no internal callers |

An isolated dead cycle is detected with an iterative Tarjan SCC pass and reported at its root; downstream callees of a dead root are suppressed.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Input | `.rgctl/graph.snapshot.bin` + typed topology |
| Output | `DeadCodeReport` (`schema_version = 1`) |
| Summary | total/reachable/dead symbols, entry points, returned count |
| Finding | name, qualified name, file, lines, node type, kind, confidence, reason, node ID |
| Filtering | `--confidence`, `--entry-point`, `--exclude`, `--include-tests` |

## 4. CLI Contract & Implementation Map

```bash
rgctl -f json dead-code
rgctl -f json dead-code --confidence high
rgctl -f json dead-code --entry-point 'src/main.rs' --entry-point 'Controller*'
```

| Component | Source |
|---|---|
| Analyzer | `crates/rgctl-analysis/src/dead_code.rs` |
| CLI | `src/cli/dead_code.rs`, `src/cli/dead_code_output.rs` |
| Schema | `DeadCodeReport` in `dead_code.rs` |

## 5. Limits & Boundaries

- Framework callbacks, reflection, dynamic imports, and external consumers can make live code look dead.
- Public APIs are intentionally low confidence. A finding is deletion evidence, not permission to delete.
- Unsupported framework annotations and dynamic route registration can miss roots.
- The graph must be reasonably current; a stale index produces stale findings.

## 6. Validation

Tests cover entry-point seeding, framework annotation matching, public/private confidence, isolated dead cycles, imports, and JSON output. Validate a high-confidence deletion against callers and tests before acting.

## Related

- [Dead-code guide](https://rgctl.io/docs/guides/dead-code-detection/)
- [Graph storage](../graph-storage-architecture.md)
- [Framework extraction](framework-extraction-design.md)
