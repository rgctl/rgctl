# Reviewing rgctl (normative)

How to review a PR, branch, or uncommitted worktree in this repository — for human reviewers and for AI agents asked to review.

**Precedence:** [`PRACTICES.md`](PRACTICES.md) defines what is correct. `REVIEW.md` defines how to review and what blocks. [`AGENTS.md`](AGENTS.md) defines process and gates. If two of them disagree, fix the disagreement in the same PR.

**`REVIEW.md` vs `REVIEW_REPORT.md`:** this file is policy and is committed. `REVIEW_REPORT.md` is generated output for one review — it is gitignored, never committed.

---

## 1. Scope and triggers

A review happens when: opening or approving a PR, comparing a branch to a base ref, reviewing uncommitted edits, or answering "what does this change break?"

Out of scope: **posting to GitHub/GitLab**, starting `rgctl serve` or `--watch`, and style review (that is `rustfmt`/`clippy` in CI). The review produces a session verdict and a local report only.

**This file is repo-local.** Consumer repositories that install the `rgctl-review` skill may have their own `REVIEW.md`/`PRACTICES.md` or none at all. Absent those files, the skill's built-in defaults apply; the rules below are not appropriate for someone else's codebase.

## 2. Two prep paths

Pick the cheaper path that matches the diff.

| Path | Use when | Requirement |
|---|---|---|
| **0a — worktree** | Uncommitted local edits, ≤10 dirty files | `.rgctl/graph.snapshot.bin` exists for `HEAD` |
| **0b — base ref** | Branch/PR vs base, large or many-file diff | A **base graph artifact** (`.rgctl-base/`, `$RGCTL_BASE_ARTIFACT`, or `--base-artifact`) |

For 0b the base artifact is **mandatory** — `--base-ref` alone is not enough, and the base graph must be discovered at the base ref, never copied from the PR branch. On 1K+ file repos prefer a pre-seeded base: worktree discover is expensive. Always constrain discover with `--with-limits`.

## 3. Procedure

Full command blocks, parsing notes, and JSON field names: [`skills/rgctl-review/SKILL.md`](skills/rgctl-review/SKILL.md) §0a/0b/1–4. The sequence:

1. **Prep** — resolve the base artifact (0b) or confirm the HEAD snapshot (0a).
2. **Call-path delta** — `rgctl -f json review paths …` → `.rgctl/review-paths.json`. Read `change_summary.call_edges`, per-symbol `path_delta[]`, and `truncation`.
3. **Blast radius** — `rgctl -f json blast-radius --classify-boundary <symbol>` for the top impacted symbols.
4. **Policy gate** — `rgctl -f json review check --policy-file …` when a policy exists.
5. **Practices audit** — walk the diff against every `B` rule in [`PRACTICES.md`](PRACTICES.md) §Rules. This is the part no tool does for you.
6. **Report** — write `REVIEW_REPORT.md` (§7), then emit the four-section summary and verdict.

Architecture markdown is a **soft, advisory** pass: at most 5 files from `ARCHITECTURE.md`, `docs/architecture*`, `docs/adr/**`, `ADR/**`, plus `README.md` under directories the diff touches (excluding `target/`, `node_modules/`, vendored trees). Findings cite evidence and go under §2/Concerns; they **never alone** set RED.

Bounded by default: `--max-symbols 25`, `--fanout 5`, `--upstream-depth 2`, `--downstream-depth 1`. Raise them deliberately and say why.

## 4. Verdicts

First match wins.

| Verdict | When |
|---|---|
| **RED** | Policy reports **new** or **regression**; security/auth/PII/payment integrity is broken without mitigation; a `B` violation of **P6** (silent cap), **P7** (CLI surface), or **P11** (determinism) |
| **YELLOW** | Hot-path behavior change without a test; medium+ blast radius with weak coverage; other `B` violations that are acknowledged and tracked; evidence-linked architecture-doc concern |
| **GREEN** | Nits, small blast radius, no policy finding, no `B` violation |

RED requires non-empty **Blockers**. A `B` violation is never downgraded to a nit because the code "works on the fixture" — fixture-scale is not evidence (§6).

## 5. The audit

The diff is audited against [`PRACTICES.md`](PRACTICES.md) `B` rules. For each hit record: rule ID, `path:line`, what the diff does, and the correct shape.

| Situation | Handling |
|---|---|
| Rule genuinely does not apply | Accept a `// PRACTICES Pn: n/a — <reason>` waiver, verify the reason, keep it visible in the review |
| Rule applies, author disagrees | Point at the evidence appendix; if the rule itself is wrong, that is §9 |
| Rule violates but is pre-existing, not in the diff | Note it as a follow-up, do not block this PR |
| Guarded rule (see `Guard` column) | Ask for the guard test to be green, no argument needed |

## 6. Evidence bar

Performance claims need measurement; the reviewer's job is to check the claim's shape, not to re-run the corpus.

| Claim | Required evidence |
|---|---|
| "Faster / no regression" | Cold `[profile]` run: `cargo build --release --bin rgctl`, `rm -rf <corpus>/.rgctl/`, run from inside the corpus, `RUST_LOG=info,profile=info` |
| Wall-time comparison | Median of ≥3 runs, before/after, same machine |
| Memory | Peak RSS reported alongside wall time |
| Stage accounting | `|wall_secs - accounted_secs| < 0.5 s` (`cargo test --test cli_contracts profile_stage_accounting`) |
| Scale-sensitive change | The relevant Gate A/B test named and run (see [`AGENTS.md`](AGENTS.md) §Gate A) |

Warm or partial `.rgctl/` invalidates any wall-time claim — check for it before believing a number. Evidence-table form: [`docs/internal/PR-check.md`](docs/internal/PR-check.md) §7. Baselines are owned by `tests/scale_perf/cold_profile_gates.rs`; never quote a number from prose.

## 7. Output contract

### 7a. `REVIEW_REPORT.md` (generated, gitignored, fixed H2 order)

```markdown
# Review Report

## Overview
## Verdict
### Concerns
## Impact Diagram
## Change Set
## Changes
## Blast Radius
## Communities
## Policy Findings
## Test Handoff
## Sources
```

Under **Impact Diagram**: exactly one fenced `mermaid` block (`flowchart LR`), ≤25 nodes, built from the path delta and blast radius only; with no delta, `base → head` labelled `no path delta`.

### 7b. Chat summary (always, even for a trivial diff)

```markdown
## Verdict: 🟡 YELLOW — <one sentence why>

## 1. High-level Summary
## 2. Call-Path & Architecture Impact
## 3. Test Coverage & Regressions
## 4. Line-by-Line Feedback

## Guidelines
### Concerns
### Blockers
### Open questions
### What's fine
```

Every §4 bullet starts with `` `path:line` `` or `` `path:start-end` `` (new-file line numbers) and ends with the rule ID when one applies. No rule ID, no blocking claim.

## 8. Author self-review (before requesting review)

Answer these in the PR body; a reviewer who has to extract them will send it back.

- [ ] Diff touches a [hot path](PRACTICES.md#scope)? Then: no `B` violation, or a waiver with a reason.
- [ ] Every new test uses canonical `-f json` verbs or typed snapshot APIs — never `rgctl gql` (P15).
- [ ] Perf-sensitive? Cold profile attached: commands run, `[profile] discover summary`, gate test names (§6).
- [ ] New CLI surface? Both human and `-f json` modes exercised, and flags documented with values that exist (P7).
- [ ] `./scripts/preflight-pr.sh` green, and the commands you ran are listed in the PR.

Test selection by touched area: [`docs/contributor-checklist.md`](docs/contributor-checklist.md) §4. Language work: [`docs/language-testing-guide.md`](docs/language-testing-guide.md) (Tier matrix, invariants fail closed — never weaken an invariant to go green).

## 9. Disagreement and exceptions

If a review says a `B` rule is violated and the author believes the rule is wrong (not merely inconvenient):

1. Do **not** quietly deviate, and do not have the reviewer silently accept it.
2. Open the rule change: amend [`PRACTICES.md`](PRACTICES.md) with the reason, ideally with the measurement or incident that justifies the change.
3. The rule change needs maintainer review on its own merits, separately from the PR that motivated it.

The reviewer's job is to hold the line the repository has agreed on, not to invent a second one in the PR comments. New rules discovered during review go into `PRACTICES.md` in a follow-up — not into ad-hoc review comments that the next PR cannot see.

## 10. Sources of truth

| Topic | Owner |
|---|---|
| Correct shapes, severity, guards | [`PRACTICES.md`](PRACTICES.md) |
| Why each rule exists (incidents, numbers) | [evidence appendix](docs/internal/pr-review-checklist.md) |
| Review command mechanics, JSON fields | [`skills/rgctl-review/SKILL.md`](skills/rgctl-review/SKILL.md) |
| Gates, tests, benches, profiles | [`AGENTS.md`](AGENTS.md) |
| Cold profile stages and baselines | [`docs/internal/profile.md`](docs/internal/profile.md) |
| Evidence-table form, parallelism questions | [`docs/internal/PR-check.md`](docs/internal/PR-check.md) |
| Test matrix by touch area | [`docs/contributor-checklist.md`](docs/contributor-checklist.md) §4 |
