//! Pinned SQL grammar with a focused quoted-identifier lexer correction.
use tree_sitter_language::LanguageFn;

extern "C" {
    fn tree_sitter_sql() -> *const ();
}

/// SQL language function for Tree-sitter.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_sql) };

/// Generated named-node schema for this grammar.
pub const NODE_TYPES: &str = include_str!("../../src/node-types.json");

/// Upstream SQL highlighting query.
pub const HIGHLIGHTS_QUERY: &str = include_str!("../../queries/highlights.scm");
