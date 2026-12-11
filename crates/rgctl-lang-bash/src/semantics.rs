//! bash ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics::new(
    "bash",
    CallNamespace::NamedCallables,
    true,
    no_additional_bindings,
);
