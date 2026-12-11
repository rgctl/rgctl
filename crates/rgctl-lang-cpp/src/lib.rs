//! Language plugin crate for rgctl — C++ (tree-sitter-cpp).
//!
//! ## Honesty limits
//!
//! - **Templates:** `template_declaration` symbols carry `metadata.is_template`; no
//!   per-instantiation matrix or SFINAE-aware resolution.
//! - **ADL / overloads:** `Calls` use best-effort callee names and `to_qualified_hint`;
//!   argument-dependent lookup and overload sets are not modeled.
//! - **Separate compilation:** symbols and relations are per translation unit; ODR
//!   merge across `.cpp`/`.hpp` pairs is not performed.
//! - **Friends:** not extracted as first-class graph semantics.
//! - **Macros:** `#define` / function-like macros are not indexed as graph `Macro`
//!   nodes (same policy as C — avoids kernel-scale node explosion).
//! - **Concepts:** `concept_definition` is a `TypeAlias`-like symbol (`metadata.kind`);
//!   requires-expressions are not modeled as constraints edges.

use rgctl_registry::LanguageRegistry;
use std::sync::Arc;

#[cfg(test)]
mod ast_coverage;
mod depth;
mod plugin;
mod single_pass;
pub use plugin::CppPlugin;

/// Register this language plugin.
#[allow(clippy::expect_used, clippy::missing_panics_doc)]
pub fn register(registry: &mut LanguageRegistry) {
    registry.register_language_plugin(Arc::new(CppPlugin::new().expect("init CppPlugin")));
}

mod semantics;
