//! Language plugin crate for rgctl
//!
//! ## Honesty limits
//!
//! - **`tsconfig` paths / `baseUrl`:** Not resolved — imports are per-file only.
//! - **Type-only erasure:** Types inform hints (`to_type_hint`) but are not a full type checker.
//! - **Decorator factories:** `AnnotatedWith` targets the outer decorator identifier.

use rgctl_registry::LanguageRegistry;
use std::sync::Arc;

#[cfg(test)]
mod ast_coverage;
mod plugin;
mod single_pass;
pub use plugin::TypeScriptPlugin;

/// Register this language plugin.
#[allow(clippy::expect_used, clippy::missing_panics_doc)]
pub fn register(registry: &mut LanguageRegistry) {
    registry.register_language_plugin(Arc::new(
        TypeScriptPlugin::new().expect("init TypeScriptPlugin"),
    ));
}

mod member_contracts;
mod semantics;
