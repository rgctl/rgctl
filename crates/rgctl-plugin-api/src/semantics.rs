//! Executable per-language ownership and binding contracts.
use crate::LexicalCallTargets;
use tree_sitter::Node;

/// Whether ordinary values share the namespace used by bare named calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallNamespace {
    Values,
    NamedCallables,
    Structural,
}
/// A language-owned observer, invoked by the existing bounded traversal.
pub type BindingObserver =
    for<'tree, 'source> fn(Node<'tree>, &'source [u8], &mut LexicalCallTargets<'source>);
/// Rules selected once per file; no second language registry is required.
pub struct LanguageSemantics {
    pub id: &'static str,
    /// Bump when executable ownership or binding rules change; facts caches
    /// include this version in the selected plugin's fingerprint.
    pub version: u32,
    /// Native fact identities or targets depend on the physical source path.
    /// Such facts may be reused at that path, but not transplanted by content.
    pub path_sensitive_facts: bool,
    pub call_namespace: CallNamespace,
    pub function_items_capture: bool,
    pub observe_bindings: BindingObserver,
    /// The adapter supplies all binders rather than extending legacy defaults.
    pub native_bindings: bool,
    /// Additional lexical containers in this grammar.
    pub lexical_scope: fn(&str) -> bool,
    /// Applicability policy for source signatures in this language.
    pub signature_matcher: Option<crate::SignatureMatcher>,
    /// Language-owned hierarchy order used by the authoritative resolver.
    pub dispatch_policy: crate::DispatchPolicy,
}
impl LanguageSemantics {
    pub const fn new(
        id: &'static str,
        call_namespace: CallNamespace,
        function_items_capture: bool,
        observe_bindings: BindingObserver,
    ) -> Self {
        Self {
            id,
            version: 2,
            path_sensitive_facts: false,
            call_namespace,
            function_items_capture,
            observe_bindings,
            native_bindings: false,
            lexical_scope: |_| false,
            signature_matcher: None,
            dispatch_policy: crate::DispatchPolicy::ClassOverInterface,
        }
    }
}
/// Default for languages without additional syntax-specific binding events.
pub fn no_additional_bindings(_: Node<'_>, _: &[u8], _: &mut LexicalCallTargets<'_>) {}
