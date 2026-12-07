# Git Co-Change & Temporal Coupling — Engineering Design

**Primary crates:** `rgctl-analysis`  
**Opt-in:** `rgctl discover . --with-git`

## 1. System Overview & Data Flow

Co-change is an optional temporal signal derived from git history. It answers “which files repeatedly change together?” and is deliberately excluded from call-traversal and behavioral centrality defaults.

```text
git log --numstat (bounded)
  -> per-file churn
  -> commit/file incidence
  -> sparse co-change pairs
  -> CoChangesWith edges
  -> churn/hotspot metrics
```

## 2. Algorithm

Defaults:

| Setting | Default |
|---|---|
| Max commits scanned | 500 |
| Since window | `90.days` |
| Minimum shared commits | 3 |
| Minimum Jaccard | 0.25 |
| Max files per commit | 50 |
| Max co-change edges per file | 15 |

For each non-mega, non-empty commit:

1. collect indexed files touched;
2. accumulate commit count, lines added/deleted, last modification time;
3. compute recency-weighted churn:

```text
sum ln(1 + added + deleted) * exp(-λ * age_days)
λ = ln(2) / 30
```

4. count file pairs;
5. keep pairs meeting minimum shared commits and Jaccard threshold;
6. emit top-K directed `CoChangesWith` edges per file.

Mega-commits above the file threshold are skipped for both churn and co-change.

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Input | git history + file nodes |
| Per-file | commits, added/deleted lines, last timestamp, recency churn, hotspot score |
| Edge | `CoChangesWith` with co-change evidence |
| Report | commits scanned/used, files indexed, edges emitted |

## 4. CLI Contract & Implementation Map

```bash
rgctl discover . --with-git
rgctl -f json relations -e cochangeswith
rgctl metrics --churn
```

| Component | Source |
|---|---|
| Git stream / churn / co-change | `crates/rgctl-analysis/src/git_churn.rs` |
| Discovery integration | `src/cli/discover_impl.rs` |
| Edge schema | `crates/rgctl-graph/src/schema.rs` |

## 5. Limits & Boundaries

- Commit granularity, squash merges, and bulk commits distort the signal.
- Co-change is temporal evidence, not a runtime dependency.
- A file absent from the last 500 commits or 90 days is invisible.
- `CoChangesWith` is excluded from call-traversal defaults by design.
- Missing git history or a non-git checkout yields an empty report, not a failed discover.

## 6. Validation

Tests cover recency weighting, mega-commit filtering, Jaccard/top-K sparsification, and edge emission. Validate on a repository with known coupled files before using the signal in review or migration decisions.

## Related

- [Graph metrics](graph-metrics-design.md)
- [Complexity metrics](complexity-metrics-design.md)
- [Multi-repo merge](multi-repo-merge-design.md)
