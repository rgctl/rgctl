//! erb ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = {
    let mut rules = LanguageSemantics::new(
        "erb",
        CallNamespace::Structural,
        true,
        no_additional_bindings,
    );
    rules.version = 2;
    rules
};
