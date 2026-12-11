# Complexity Metrics — Engineering Design

**Primary crates:** `rgctl-analysis`, `rgctl`  
**Computed by:** discovery analytics; exposed through discovery/inventory output

## 1. System Overview & Data Flow

Complexity is extracted with each function, not recomputed from source at query time.

```text
Language extraction
  -> cyclomatic / cognitive counters + LOC
  -> function node properties
  -> complexity report and repository aggregates
  -> metrics / hotspot views
```

## 2. Algorithm

For every function node:

- read `cyclomatic`, `cognitive`, and `loc` properties (defaulting conservatively);
- classify cyclomatic complexity;
- aggregate average/max and counts by level.

Classification:

| Level | Cyclomatic |
|---|---|
| Low | 0–5 |
| Medium | 6–10 |
| High | 11–20 |
| Critical | >20 |

The git churn pass separately computes file hotspot score:

```text
hotspot_score = recency_churn_score * ln(1 + max_cyclomatic_in_file)
```

Recency churn uses a 30-day half-life (`ln(2) / 30`).

## 3. Inputs, Outputs & Artifacts

| Item | Contract |
|---|---|
| Per-function input | `cyclomatic`, `cognitive`, `loc` node properties |
| Report | per-function complexity + counts by level + average/max |
| Discovery summary | average complexity and high/medium counts |
| Hotspot input | max cyclomatic per file + git churn score |

## 4. CLI Contract & Implementation Map

There is no separate `rgctl complexity` command. Complexity is part of `discover` analytics and appears in inventory/metrics surfaces.

```bash
rgctl discover .
rgctl -f json inventory --by type
rgctl metrics --churn
```

| Component | Source |
|---|---|
| Complexity report | `crates/rgctl-analysis/src/complexity.rs` |
| Discovery integration | `src/cli/discover_impl.rs` |
| Churn/hotspot score | `crates/rgctl-analysis/src/git_churn.rs` |

## 5. Limits & Boundaries

- Cyclomatic and cognitive counters depend on language extraction.
- Thresholds are heuristics, not defect prediction.
- Generated code, large switch tables, and test fixtures need context.
- Complexity does not replace review, tests, or blast-radius analysis.

## 6. Validation

Unit tests cover threshold classification and aggregate counts. Fixture repositories verify discovery's average/high/medium summary. Hotspot validation requires a real git history and is checked separately from structural complexity.

## Related

- [Graph metrics](graph-metrics-design.md)
- [Co-change](co-change-design.md)
