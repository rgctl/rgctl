# Pinned Puppet grammar

This package vendors upstream Puppet1.3.0 at immutable revision
`15f192929b7d317f5914de2b4accd37b349182a6` with two focused grammar changes.
It retains ABI14 and all existing named kinds. Regenerate with Tree-sitter
CLI0.27.2: `tree-sitter generate --abi 14`. Generated sources are checked in;
normal Rust builds require no generator or network. See PROVENANCE.json.
