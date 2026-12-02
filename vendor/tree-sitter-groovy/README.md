# Pinned Groovy grammar

This production-only package vendors upstream `tree-sitter-groovy` 0.1.2 at
`70efb0b9b50f95bcbd89dcfd42b275e0304e10cf`, with focused syntax corrections.
It preserves all existing named node kinds and fields and uses Tree-sitter ABI14.
The inherited Java0.23.4 grammar is included for offline regeneration.

Regenerate in this directory using Tree-sitter CLI0.24.4 and Node22:
`tree-sitter generate --abi 14`.

See `PROVENANCE.json` for exact tool and dependency provenance. Generated sources
are checked in; building this Rust package requires no generator or network.
