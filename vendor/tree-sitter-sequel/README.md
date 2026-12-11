# Pinned SQL grammar (`tree-sitter-sequel`)

This production-only package vendors upstream `tree-sitter-sequel` 0.3.11
(`DerekStride/tree-sitter-sql` at `7b51ecda191d36b92f5a90a8d1bc3faef1c7b8b8`),
with a focused lexer correction so SQL doubled double-quotes (`""`) stay inside
a single quoted identifier token. It preserves all existing named node kinds and
fields and uses Tree-sitter ABI 14.

Regenerate in this directory using Tree-sitter CLI 0.24.4 and Node 22:
`tree-sitter generate --abi 14`.

See `PROVENANCE.json` for exact tool and file-hash provenance. Generated sources
are checked in; building this Rust package requires no generator or network.
