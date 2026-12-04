//! Language plugin crate for rgctl
//!
//! ## Honesty limits
//!
//! - **DI ambiguity:** Constructor injection (`IServiceCollection`, `IHostApplicationBuilder`)
//!   is not resolved at discover time — field/property type hints are best-effort from
//!   declarations in the same compilation unit. See [issue #75](https://github.com/rgctl/rgctl/issues/75).
//! - **`global using`:** Project-wide usings are invisible when indexing a single file.
//! - **Source generators / partial types:** Cross-file partial class merge is out of scope.

use rgctl_registry::LanguageRegistry;
use std::sync::Arc;

mod signature;

#[cfg(test)]
mod ast_coverage;
mod plugin;
mod single_pass;
pub use plugin::CSharpPlugin;

/// Register this language plugin.
#[allow(clippy::expect_used, clippy::missing_panics_doc)]
pub fn register(registry: &mut LanguageRegistry) {
    registry.register_language_plugin(Arc::new(CSharpPlugin::new().expect("init CSharpPlugin")));
}

mod semantics;
