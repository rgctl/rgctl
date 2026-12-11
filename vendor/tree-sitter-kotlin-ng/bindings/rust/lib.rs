//! Pinned Kotlin grammar with a focused closing-brace scanner correction.
use tree_sitter_language::LanguageFn;

extern "C" {
    fn tree_sitter_kotlin() -> *const ();
}

/// Kotlin language function for Tree-sitter.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_kotlin) };

/// Generated named-node schema for this grammar.
pub const NODE_TYPES: &str = include_str!("../../src/node-types.json");
