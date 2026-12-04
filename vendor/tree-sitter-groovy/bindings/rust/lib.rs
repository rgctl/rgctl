//! Legacy-compatible Groovy grammar with focused rgctl syntax corrections.
use tree_sitter_language::LanguageFn;

extern "C" {
    fn tree_sitter_groovy() -> *const ();
}

/// Groovy language function for Tree-sitter.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_groovy) };

/// Generated named-node schema for this grammar.
pub const NODE_TYPES: &str = include_str!("../../src/node-types.json");
