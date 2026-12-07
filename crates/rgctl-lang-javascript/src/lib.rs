//! Language plugin crate for rgctl
//!
//! ## Honesty limits
//!
//! - **Bundler aliases:** `import from '@/foo'` and package.json `exports` are not resolved.
//! - **Dynamic `import()` / `require(expr)`:** Only static string literal `require('mod')` is indexed.
//! - **Re-exports:** Export metadata records the statement text; chained re-export targets are not followed.

use rgctl_registry::LanguageRegistry;
use std::sync::Arc;

#[cfg(test)]
mod ast_coverage;
mod plugin;
mod single_pass;
pub use plugin::JavaScriptPlugin;

/// Register this language plugin.
#[allow(clippy::expect_used, clippy::missing_panics_doc)]
pub fn register(registry: &mut LanguageRegistry) {
    registry.register_language_plugin(Arc::new(
        JavaScriptPlugin::new().expect("init JavaScriptPlugin"),
    ));
}

mod semantics;
