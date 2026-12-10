# Runtime reachability graph projection

The independent [proof and conformance suite](https://github.com/rgctl/ckg-correctness/tree/132af77e42010e45834208adc7a0874494532c17/spec/reachability) define the boundary, premises, and Go obligation inventory.

`rgctl cpg reachability --from <UUID> --to <UUID>` follows `Calls` forward and `Overrides` backward. A registered invocation provider can add steps from validated CFG and operand facts, including calls through function values. `Implements` records type membership. `References` records that a value was mentioned or supplied. Neither edge establishes an invocation on its own.

A candidate path is evidence of possible reachability. An exclusion requires complete invocation coverage under the selected boundary. Missing or stale procedural evidence leaves the assessment unknown. Capture operands with `rgctl discover . --with-operands`.

The `reachability_lifecycle` CLI contract tests cover the projection across persisted snapshots, cache reuse, spill, incremental updates, and merge.
