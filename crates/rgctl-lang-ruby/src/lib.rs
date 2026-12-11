//! Ruby language plugin for rgctl (Tier 1).
//!
//! Honesty limits: no `$LOAD_PATH`/Bundler resolution, no method lookup or `super`
//! targets, dynamic `send`/`method_missing` marked `metadata.unresolved`, blocks/yield
//! CFG is conservative. See `docs/ruby-extract-honesty.md`.

use rgctl_registry::LanguageRegistry;
use std::sync::Arc;

#[cfg(test)]
mod ast_coverage;
mod plugin;
mod single_pass;
pub use plugin::RubyPlugin;

/// Register the Ruby language plugin.
#[allow(clippy::expect_used, clippy::missing_panics_doc)]
pub fn register(registry: &mut LanguageRegistry) {
    registry.register_language_plugin(Arc::new(RubyPlugin::new().expect("init RubyPlugin")));
}

mod semantics;
