# Pinned runtime reachability inputs

The standalone [ckg-correctness repository](https://github.com/rgctl/ckg-correctness) owns the theorem in
`spec/proofs/runtime-reachability.md`, the Go instance in
`spec/proofs/languages/go.md`, the Go fixtures and oracle, and the finite graph
model. [REVISION](cpg-conformance/REVISION) records the full upstream commit.
Only the inputs used by rgctl's tests are vendored here. A fresh rgctl checkout
can run those tests without cloning the upstream repository.

The [rgctl interpretation](../../docs/proofs/runtime-reachability.md) defines the
edge projection. The [Go audit](../../docs/proofs/languages/go.md) maps the
upstream obligations to rgctl tests. The fixtures in
[the regression directory](../fixtures/runtime_reachability/go) exercise rgctl
implementation details and retain their own expected results.

The standalone repository runs its black-box Go reachability test by invoking
the public `discover`, `find`, and `cpg reachability` commands on a built rgctl
binary.

## Verify or update the pin

Run these commands from the rgctl repository root. Set `upstream` to a local
checkout of `ckg-correctness`. To verify the checked-in bytes:

```sh
upstream=../ckg-correctness
vendor=tests/conformance/cpg-conformance
stage=$(mktemp -d)
rev=$(cat "$vendor/REVISION")
git -C "$upstream" archive "$rev" -- LICENSE corpora/go runner/reachability.rs toolchains/go/oracle/main.go > "$stage/inputs.tar" &&
mkdir "$stage/inputs" &&
tar -xf "$stage/inputs.tar" -C "$stage/inputs" &&
printf '%s\n' "$rev" > "$stage/inputs/REVISION" &&
diff -ru "$stage/inputs" "$vendor"
```

To update, select the new upstream commit with `git -C "$upstream" rev-parse 'HEAD^{commit}'`
and assign its full hash to `rev`. Export to a fresh staging directory as above.
Review the directory diff, replace the vendored tree with the staged inputs, and
run the Go audit, including its compiler-backed tests, before committing the
new inputs and revision together:

```sh
cargo test --test cli_contracts runtime_reachability_conformance:: -- --include-ignored
```
