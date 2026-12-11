//! markdown ownership and lexical-binding policy. Syntax-specific rules live here.
use rgctl_plugin_api::{CallNamespace, LanguageSemantics, no_additional_bindings};
pub(crate) static SEMANTICS: LanguageSemantics = LanguageSemantics {
    version: 3,
    path_sensitive_facts: true,
    ..LanguageSemantics::new(
        "markdown",
        CallNamespace::Structural,
        true,
        no_additional_bindings,
    )
};

/// CommonMark 0.31.2 §6.3 compares raw labels after full Unicode folding and
/// collapsing spaces, tabs, and line endings. Escapes/entities are not decoded,
/// and other Unicode whitespace is not interchangeable with an ASCII space.
pub(crate) fn normalize_reference_label(label: &str) -> String {
    let label = label
        .strip_prefix('[')
        .and_then(|label| label.strip_suffix(']'))
        .unwrap_or(label);
    let mut normalized = String::with_capacity(label.len());
    for word in label
        .split([' ', '\t', '\r', '\n'])
        .filter(|word| !word.is_empty())
    {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    unicase::UniCase::new(normalized).to_folded_case()
}

/// Allocate from all previously emitted slugs, including generated suffixes.
/// Counts remain per base so ordinary duplicate headings retain their identities.
pub(crate) fn unique_slug(
    base: &str,
    used: &mut std::collections::HashMap<String, usize>,
) -> String {
    if !used.contains_key(base) {
        used.insert(base.to_owned(), 1);
        return base.to_owned();
    }
    let mut suffix = used.get(base).copied().unwrap_or(1).max(1) + 1;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !used.contains_key(&candidate) {
            used.insert(base.to_owned(), suffix);
            used.insert(candidate.clone(), 1);
            return candidate;
        }
        suffix += 1;
    }
}
