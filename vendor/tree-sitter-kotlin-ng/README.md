# Pinned Kotlin grammar

This production-only package vendors tree-sitter-kotlin-ng 1.1.0 at immutable
upstream revision 77dd60ea0a9003ce062c9728a513ffe1aaff8c82.

The only scanner correction accepts the existing zero-width class-member
terminator before a closing brace when no newline is present. It is equivalent
to upstream PR 11. Generated parser/node-type files are copied byte-for-byte;
no parser regeneration or network is required to build this package.

See PROVENANCE.json for source hashes and scope. Upstream test corpus, unit
modules and doctests are excluded; existing frozen project tests validate it.
